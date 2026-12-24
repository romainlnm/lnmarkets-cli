//! A real MCP client drives the server over an in-memory pipe, against a mock API.

use std::sync::{Arc, Mutex};
use std::time::Duration;

use rmcp::model::{
    CallToolRequest, CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig,
    ClientRequest, ElicitRequestParams, ElicitResult, ElicitationAction, ElicitationCapability,
    Implementation,
};
use rmcp::service::{PeerRequestOptions, RequestContext, RunningService};
use rmcp::{ClientHandler, ErrorData, RoleClient, ServiceExt};
use serde_json::{json, Value};
use tokio::sync::Notify;
use wiremock::matchers::{method, path};
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use crate::api::auth::generate_signature;
use crate::api::LnmClient;
use crate::config::{Credentials, Network};

use super::{ApprovalPolicy, LnMarketsServer};

const SECRET: &str = "secret";
const TRADE_ID: &str = "d0b9f9a0-4f6e-4a5a-8b7a-7f0f5f9a8a1e";
/// 10,000,000 sats
const INVOICE: &str = "lnbc100m1pjxyz";

#[derive(Debug, Clone)]
enum Reply {
    /// The client declares no elicitation support
    CannotAsk,
    Answer(ElicitationAction),
    Never,
    /// Accept, but only once the server has withdrawn its prompt
    AcceptOnceWithdrawn,
}

#[derive(Clone)]
struct User {
    reply: Reply,
    prompts: Arc<Mutex<Vec<String>>>,
    prompted: Arc<Notify>,
    withdrawn: Arc<Notify>,
}

impl ClientHandler for User {
    fn get_info(&self) -> ClientConfig {
        let mut capabilities = ClientCapabilities::default();
        if !matches!(self.reply, Reply::CannotAsk) {
            capabilities.elicitation = Some(ElicitationCapability::default());
        }
        ClientConfig::new(capabilities, Implementation::new("test", "0"))
    }

    async fn create_elicitation(
        &self,
        request: ElicitRequestParams,
        context: RequestContext<RoleClient>,
    ) -> Result<ElicitResult, ErrorData> {
        if let ElicitRequestParams::FormElicitationParams { message, .. } = request {
            self.prompts.lock().unwrap().push(message);
        }
        self.prompted.notify_one();
        let action = match self.reply.clone() {
            Reply::CannotAsk => panic!("asked a client that cannot ask"),
            Reply::Answer(action) => action,
            Reply::Never => std::future::pending().await,
            Reply::AcceptOnceWithdrawn => {
                context.ct.cancelled().await;
                self.withdrawn.notify_one();
                ElicitationAction::Accept
            }
        };
        Ok(ElicitResult::new(action))
    }
}

struct Session {
    api: MockServer,
    client: RunningService<RoleClient, User>,
}

impl Session {
    async fn new(services: &str, policy: ApprovalPolicy, reply: Reply) -> Self {
        let credentials = Credentials {
            api_key: Some("key".into()),
            api_secret: Some(SECRET.into()),
            passphrase: Some("passphrase".into()),
        };
        Self::with_credentials(credentials, services, policy, reply).await
    }

    async fn with_credentials(
        credentials: Credentials,
        services: &str,
        policy: ApprovalPolicy,
        reply: Reply,
    ) -> Self {
        let api = MockServer::start().await;
        let ok = |body: Value| ResponseTemplate::new(200).set_body_json(body);
        Mock::given(method("GET"))
            .and(path("/v3/markets"))
            .respond_with(ok(json!([
                { "id": "inverse_perp:btc_usd", "quantityUnit": "usd" },
                { "id": "quanto_perp:xau_usdt", "quantityUnit": "oz" }
            ])))
            .mount(&api)
            .await;
        Mock::given(method("GET"))
            .and(path("/v3/perp/isolated/trade"))
            .respond_with(ok(json!({
                "id": TRADE_ID,
                "instrument": "inverse_perp",
                "pair": "btc_usd",
                "side": "sell",
                "leverage": 12.5,
                "margin": 5000,
                "price": 48000.5,
                "stoploss": 50000,
                "takeprofit": 0,
                "pl": -120
            })))
            .mount(&api)
            .await;
        for verb in ["GET", "POST", "PUT", "DELETE"] {
            Mock::given(method(verb))
                .respond_with(ok(json!({ "ok": true })))
                .with_priority(10)
                .mount(&api)
                .await;
        }

        let http = LnmClient::new(Network::Testnet, Some(credentials))
            .unwrap()
            .with_base_url(api.uri());
        let services = services.parse().unwrap();
        let server = LnMarketsServer::new(http, Network::Testnet, &services, policy);

        let (server_io, client_io) = tokio::io::duplex(64 * 1024);
        tokio::spawn(async move { server.serve(server_io).await.unwrap().waiting().await });
        let user = User {
            reply,
            prompts: Arc::default(),
            prompted: Arc::default(),
            withdrawn: Arc::default(),
        };
        let client = user.serve(client_io).await.unwrap();

        Self { api, client }
    }

    async fn call(&self, tool: &'static str, arguments: Value) -> CallToolResult {
        self.client.call_tool(call(tool, arguments)).await.unwrap()
    }

    /// The requests that could change something
    async fn writes(&self) -> Vec<Request> {
        let mut requests = self.requests().await;
        requests.retain(|request| request.method.as_str() != "GET");
        requests
    }

    async fn requests(&self) -> Vec<Request> {
        self.api.received_requests().await.unwrap()
    }

    fn prompts(&self) -> Vec<String> {
        self.client.service().prompts.lock().unwrap().clone()
    }
}

fn call(tool: &'static str, arguments: Value) -> CallToolRequestParams {
    CallToolRequestParams::new(tool).with_arguments(arguments.as_object().unwrap().clone())
}

fn text(result: &CallToolResult) -> &str {
    &result.content[0].as_text().unwrap().text
}

/// Every tool that needs approval: its arguments, then the request it sends.
fn writes() -> Vec<(&'static str, Value, &'static str, &'static str, Value)> {
    let on_trade = |field: Value| merge(json!({ "id": TRADE_ID, "market": "inverse_perp:btc_usd" }), field);
    let sent = |field: Value| {
        merge(json!({ "id": TRADE_ID, "instrument": "inverse_perp", "pair": "btc_usd" }), field)
    };
    let trailing = json!({ "stoploss": { "mode": "trailing", "value": 0.05 } });

    vec![
        (
            "open_trade",
            market_order(),
            "POST",
            "/v3/perp/isolated/trade",
            json!({
                "instrument": "quanto_perp",
                "pair": "xau_usdt",
                "side": "buy",
                "type": "market",
                "quantity": 0.05,
                "leverage": 10,
                "stoploss": { "mode": "fixed", "value": 3500 },
                "clientId": "order-1"
            }),
        ),
        ("close_trade", on_trade(json!({})), "POST", "/v3/perp/isolated/trade/close", sent(json!({}))),
        ("cancel_trade", on_trade(json!({})), "POST", "/v3/perp/isolated/trade/cancel", sent(json!({}))),
        ("update_stoploss", on_trade(trailing.clone()), "PUT", "/v3/perp/isolated/trade/stoploss", sent(trailing)),
        (
            "update_takeprofit",
            on_trade(json!({ "price": 60000 })),
            "PUT",
            "/v3/perp/isolated/trade/takeprofit",
            sent(json!({ "value": 60000 })),
        ),
        ("remove_stoploss", on_trade(json!({})), "DELETE", "/v3/perp/isolated/trade/stoploss", sent(json!({}))),
        ("remove_takeprofit", on_trade(json!({})), "DELETE", "/v3/perp/isolated/trade/takeprofit", sent(json!({}))),
        (
            "add_margin",
            on_trade(json!({ "amount_sats": 700 })),
            "POST",
            "/v3/perp/isolated/trade/add-margin",
            sent(json!({ "amount": 700 })),
        ),
        (
            "cash_in",
            on_trade(json!({ "amount_sats": 700 })),
            "POST",
            "/v3/perp/isolated/trade/cash-in",
            sent(json!({ "amount": 700 })),
        ),
        (
            "withdraw",
            json!({ "invoice": INVOICE }),
            "POST",
            "/v3/account/withdraw/lightning",
            json!({ "invoice": INVOICE }),
        ),
    ]
}

fn merge(mut base: Value, fields: Value) -> Value {
    base.as_object_mut().unwrap().extend(fields.as_object().unwrap().clone());
    base
}

/// Verify the signature as the API does: over the query string, or over the
/// body once JavaScript has parsed and re-serialized it.
fn assert_signed(request: &Request, js_body: Option<&str>) {
    let header = |name: &str| request.headers.get(name).unwrap().to_str().unwrap().to_owned();
    let data = match js_body {
        Some(body) => body.to_owned(),
        None => request.url.query().map(|q| format!("?{q}")).unwrap_or_default(),
    };
    let expected = generate_signature(
        SECRET,
        header("LNM-ACCESS-TIMESTAMP").parse().unwrap(),
        request.method.as_str(),
        request.url.path(),
        &data,
    );
    assert_eq!(header("LNM-ACCESS-SIGNATURE"), expected);
}

fn market_order() -> Value {
    json!({
        "market": "quanto_perp:xau_usdt",
        "side": "buy",
        "type": "market",
        "quantity": 0.05,
        "leverage": 10.0,
        "stoploss": { "mode": "fixed", "value": 3500.0 },
        "client_id": "order-1"
    })
}

#[tokio::test]
async fn each_approved_write_is_sent_once_and_signed() {
    for (tool, arguments, verb, path, sent) in writes() {
        let accept = Reply::Answer(ElicitationAction::Accept);
        let session = Session::new("all", ApprovalPolicy::AskUser, accept).await;

        let result = session.call(tool, arguments).await;

        assert_ne!(result.is_error, Some(true), "{tool}: {}", text(&result));
        assert_eq!(session.prompts().len(), 1, "{tool}");
        let requests = session.writes().await;
        let [request] = requests.as_slice() else { panic!("{tool} sent {}", requests.len()) };
        assert_eq!((request.method.as_str(), request.url.path()), (verb, path), "{tool}");
        if verb == "DELETE" {
            let query: serde_json::Map<_, _> = request
                .url
                .query_pairs()
                .map(|(key, value)| (key.into_owned(), json!(value)))
                .collect();
            assert_eq!(Value::Object(query), sent, "{tool}");
            assert!(request.body.is_empty());
            assert!(!request.headers.contains_key("content-type"));
            assert_signed(request, None);
        } else {
            let body = std::str::from_utf8(&request.body).unwrap();
            assert_eq!(serde_json::from_str::<Value>(body).unwrap(), sent, "{tool}");
            assert_signed(request, Some(body));
        }
    }
}

#[tokio::test]
async fn no_write_is_sent_without_the_users_approval() {
    for reply in [
        Reply::CannotAsk,
        Reply::Answer(ElicitationAction::Decline),
        Reply::Answer(ElicitationAction::Cancel),
    ] {
        let session = Session::new("all", ApprovalPolicy::AskUser, reply.clone()).await;

        for (tool, arguments, ..) in writes() {
            let result = session.call(tool, arguments).await;
            assert_eq!(result.is_error, Some(true), "{tool} with {reply:?}");
        }

        assert!(session.writes().await.is_empty(), "sent with {reply:?}");
    }
}

#[tokio::test]
async fn the_writes_under_test_are_all_the_tools_that_need_approval() {
    let session = Session::new("all", ApprovalPolicy::AskUser, Reply::CannotAsk).await;

    let mut risky: Vec<_> = session
        .client
        .list_all_tools()
        .await
        .unwrap()
        .into_iter()
        .filter(|tool| {
            let hints = tool.annotations.clone().unwrap_or_default();
            hints.read_only_hint != Some(true) && hints.destructive_hint != Some(false)
        })
        .map(|tool| tool.name.into_owned())
        .collect();
    risky.sort();

    let mut tested: Vec<_> = writes().iter().map(|(tool, ..)| tool.to_string()).collect();
    tested.sort();
    assert_eq!(risky, tested);
}

#[tokio::test]
async fn an_approval_given_after_the_call_was_cancelled_sends_nothing() {
    let session =
        Session::new("all", ApprovalPolicy::AskUser, Reply::AcceptOnceWithdrawn).await;
    let user = session.client.service();

    let request = CallToolRequest::new(call("withdraw", json!({ "invoice": INVOICE })));
    let pending = session
        .client
        .send_cancellable_request(ClientRequest::CallToolRequest(request), PeerRequestOptions::no_options())
        .await
        .unwrap();
    user.prompted.notified().await;
    pending.cancel(None).await.unwrap();

    tokio::time::timeout(Duration::from_secs(5), user.withdrawn.notified())
        .await
        .expect("the server withdraws its prompt");
    session.call("get_account", json!({})).await;
    assert!(session.writes().await.is_empty());
}

#[tokio::test]
async fn an_unanswered_prompt_expires() {
    let session = Session::new("funding", ApprovalPolicy::AskUser, Reply::Never).await;
    tokio::time::pause();
    let asked = tokio::time::Instant::now();

    let result = session.call("withdraw", json!({ "invoice": INVOICE })).await;

    assert_eq!(result.is_error, Some(true));
    assert_eq!(asked.elapsed().as_secs(), 120);
    assert!(session.writes().await.is_empty());
}

#[tokio::test]
async fn the_prompt_shows_the_unit_the_amount_and_the_trade() {
    let decline = Reply::Answer(ElicitationAction::Decline);
    let session = Session::new("all", ApprovalPolicy::AskUser, decline).await;

    session.call("open_trade", market_order()).await;
    session.call("withdraw", json!({ "invoice": INVOICE })).await;
    session
        .call(
            "cash_in",
            json!({ "id": TRADE_ID, "market": "inverse_perp:btc_usd", "amount_sats": 700 }),
        )
        .await;

    assert_eq!(
        session.prompts(),
        [
            "LN Markets testnet. Approve?\n\
             Open a long trade on quanto_perp:xau_usdt, at the market price\n\
             Size: 0.05 oz, 10x leverage\n\
             Stop loss: 3500 USD\n\
             Take profit: none\n\
             Order id: order-1",
            "LN Markets testnet. Approve?\n\
             Withdraw 10000000 sats, plus routing fees\n\
             Invoice: lnbc100m1pjxyz",
            "LN Markets testnet. Approve?\n\
             Move 700 sats from the trade to the balance (raises its leverage)\n\
             Trade: short 12.5x on inverse_perp:btc_usd at 48000.5 USD, margin 5000 sats, P&L -120 sats, stop loss 50000 USD\n\
             Trade id: d0b9f9a0-4f6e-4a5a-8b7a-7f0f5f9a8a1e",
        ]
    );
}

#[tokio::test]
async fn an_invalid_call_never_reaches_the_user() {
    let accept = Reply::Answer(ElicitationAction::Accept);
    let session = Session::new("all", ApprovalPolicy::AskUser, accept).await;

    for (field, value) in [
        ("price", json!(3600)),
        ("margin_sats", json!(1000)),
        ("type", json!("limit")),
        ("quantity", Value::Null),
        ("market", json!("quanto_perp:nope")),
        ("client_id", json!("x\u{202e}y")),
        ("client_id", json!("x".repeat(65))),
        ("acknowledged", json!(true)),
    ] {
        let order = merge(market_order(), json!({ field: value }));
        let result = session.client.call_tool(call("open_trade", order)).await;
        assert!(!matches!(result, Ok(result) if result.is_error != Some(true)), "accepted {field}");
    }

    assert!(session.prompts().is_empty());
    assert!(session.writes().await.is_empty());
}

#[tokio::test]
async fn only_a_refusal_by_the_api_is_reported_as_final() {
    for (status, unknown) in [(409, false), (500, true), (504, true)] {
        let session = Session::new("trade", ApprovalPolicy::TrustClient, Reply::CannotAsk).await;
        let error = json!({ "code": "SOME_CODE", "message": "Some reason", "status": status });
        Mock::given(method("POST"))
            .respond_with(ResponseTemplate::new(status).set_body_json(error))
            .with_priority(1)
            .mount(&session.api)
            .await;

        let result = session.call("open_trade", market_order()).await;

        assert_eq!(result.is_error, Some(true));
        assert!(text(&result).contains("Some reason"));
        assert_eq!(text(&result).starts_with("Outcome unknown"), unknown, "{status}");
    }
}

#[tokio::test]
async fn allow_dangerous_sends_without_asking() {
    let session = Session::new("trade", ApprovalPolicy::TrustClient, Reply::CannotAsk).await;

    let result = session.call("open_trade", market_order()).await;

    assert_ne!(result.is_error, Some(true));
    assert_eq!(session.requests().await.len(), 1);
}

#[tokio::test]
async fn without_a_key_a_write_is_reported_as_not_sent() {
    let accept = Reply::Answer(ElicitationAction::Accept);
    let session =
        Session::with_credentials(Credentials::default(), "all", ApprovalPolicy::AskUser, accept)
            .await;

    for (tool, arguments) in [
        ("deposit", json!({ "amount_sats": 1000 })),
        ("withdraw", json!({ "invoice": INVOICE })),
    ] {
        let result = session.call(tool, arguments).await;
        assert_eq!(text(&result), "Not sent: no LN Markets API key is configured.", "{tool}");
    }

    assert!(session.prompts().is_empty());
}

#[tokio::test]
async fn a_disabled_service_cannot_be_called() {
    let session =
        Session::new("market,account", ApprovalPolicy::TrustClient, Reply::CannotAsk).await;

    let result = session.client.call_tool(call("withdraw", json!({ "invoice": INVOICE }))).await;

    assert!(result.is_err());
    assert!(session.requests().await.is_empty());
}

#[tokio::test]
async fn a_next_page_request_signs_its_encoded_cursor() {
    let session = Session::new("account", ApprovalPolicy::AskUser, Reply::CannotAsk).await;

    session
        .call(
            "list_trades",
            json!({
                "status": "closed",
                "market": "inverse_perp:btc_usd",
                "limit": 2,
                "cursor": { "value": "2026-01-15T10:30:00.000Z", "id": "trade-1" }
            }),
        )
        .await;

    let requests = session.requests().await;
    let query: Vec<_> = requests[0].url.query_pairs().into_owned().collect();
    let expected = [
        ("limit", "2"),
        ("instrument", "inverse_perp"),
        ("pair", "btc_usd"),
        ("cursor[value]", "2026-01-15T10:30:00.000Z"),
        ("cursor[id]", "trade-1"),
    ]
    .map(|(key, value)| (key.to_owned(), value.to_owned()));
    assert_eq!(query, expected);
    assert_signed(&requests[0], None);
}
