use anyhow::Result;
use reqwest::Method;
use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{Implementation, ProtocolVersion, ServerCapabilities, ServerConfig};
use rmcp::service::RequestContext;
use rmcp::{tool, tool_handler, tool_router, RoleServer, ServerHandler, ServiceExt};
use serde_json::{json, Value};

use crate::api::error::ApiError;
use crate::api::LnmClient;
use crate::cli::mcp::{ServiceGroup, Services};
use crate::config::Network;

use super::approval::{Approval, ApprovalPolicy};
use super::tools::{
    Deposit, GetCandles, GetTicker, GetTrade, Invoice, ListTrades, MarketId, MoveMargin, OpenTrade,
    TradeRef, TradeSummary, UpdateStoploss, UpdateTakeprofit, Withdraw,
};

const INSTRUCTIONS: &str = "Trade perpetual futures on LN Markets with isolated margin. \
    Call get_markets first: it gives each market's id, quantityUnit, quantityStep and \
    maxLeverage. Balances, margins, P&L and fees are in satoshis, prices in USD, and a trade's \
    quantity in the quantityUnit of its market.";

type ToolResult = Result<String, String>;
type Context = RequestContext<RoleServer>;

pub struct LnMarketsServer {
    client: LnmClient,
    network: Network,
    policy: ApprovalPolicy,
    router: ToolRouter<Self>,
}

impl LnMarketsServer {
    pub fn new(
        client: LnmClient,
        network: Network,
        services: &Services,
        policy: ApprovalPolicy,
    ) -> Self {
        let mut router = ToolRouter::new();
        for service in services.iter() {
            router += match service {
                ServiceGroup::Market => Self::market_tools(),
                ServiceGroup::Account => Self::account_tools(),
                ServiceGroup::Trade => Self::trade_tools(),
                ServiceGroup::Funding => Self::funding_tools(),
            };
        }

        Self {
            client,
            network,
            policy,
            router,
        }
    }

    pub async fn run(self) -> Result<()> {
        self.serve(rmcp::transport::stdio()).await?.waiting().await?;
        Ok(())
    }

    /// Public market data, signed when possible: a key can open early-access markets.
    async fn get_market_data(&self, path: &str) -> Result<Value> {
        if self.client.has_credentials() {
            self.get(path).await
        } else {
            self.client.public_request(Method::GET, path).await
        }
    }

    async fn get(&self, path: &str) -> Result<Value> {
        self.client.request(Method::GET, path, None::<&()>).await
    }

    async fn send(
        &self,
        _: Approval,
        method: Method,
        path: &str,
        body: Option<&Value>,
    ) -> ToolResult {
        let result: Result<Value> = self.client.request(method, path, body).await;
        result.map(|value| value.to_string()).map_err(|error| {
            let refused = error
                .downcast_ref::<ApiError>()
                .is_some_and(ApiError::is_refusal);
            if refused {
                error.to_string()
            } else {
                format!(
                    "Outcome unknown ({error:#}). It may have been done: check get_trade, \
                     list_trades or get_account before trying again."
                )
            }
        })
    }

    fn require_key(&self) -> Result<(), String> {
        if self.client.has_credentials() {
            Ok(())
        } else {
            Err("Not sent: no LN Markets API key is configured.".to_owned())
        }
    }

    async fn approve(
        &self,
        context: &Context,
        action: impl std::future::Future<Output = Result<String, String>>,
    ) -> Result<Approval, String> {
        self.require_key()?;
        let network = match self.network {
            Network::Mainnet => "mainnet (real funds)",
            Network::Testnet => "testnet",
        };
        self.policy.approve(context, network, action).await
    }

    async fn approve_on_trade(
        &self,
        context: &Context,
        id: &str,
        action: String,
    ) -> Result<Approval, String> {
        self.approve(context, async {
            let trade = self
                .get(&with_query("perp/isolated/trade", &[("id", id)]))
                .await
                .and_then(|trade| Ok(serde_json::from_value::<TradeSummary>(trade)?))
                .map_err(|error| {
                    format!("Not sent: could not read the trade to show it to the user ({error:#}).")
                })?;
            Ok(format!("{action}\n{trade}"))
        })
        .await
    }

    async fn quantity_unit(&self, market: &MarketId) -> Result<String, String> {
        let markets = self.get_market_data("markets").await.map_err(to_text)?;
        let id = market.to_string();
        markets
            .as_array()
            .into_iter()
            .flatten()
            .find(|listed| listed["id"] == id.as_str())
            .and_then(|listed| listed["quantityUnit"].as_str())
            .map(str::to_owned)
            .ok_or_else(|| format!("Not sent: {id} is not in get_markets."))
    }
}

fn to_text(error: anyhow::Error) -> String {
    format!("{error:#}")
}

fn read_result(result: Result<Value>) -> ToolResult {
    result.map(|value| value.to_string()).map_err(to_text)
}

fn with_query(path: &str, query: &[(&str, &str)]) -> String {
    let query: Vec<String> = query
        .iter()
        .map(|(key, value)| format!("{}={}", urlencoding::encode(key), urlencoding::encode(value)))
        .collect();
    format!("{path}?{}", query.join("&"))
}

fn trade_key(id: &str, market: &MarketId) -> Value {
    json!({ "id": id, "instrument": market.instrument, "pair": market.pair })
}

fn trade_query(path: &str, id: &str, market: &MarketId) -> String {
    let MarketId { instrument, pair } = market;
    with_query(path, &[("id", id), ("instrument", instrument), ("pair", pair)])
}

#[tool_router(router = market_tools)]
impl LnMarketsServer {
    #[tool(
        description = "List the tradable markets with their id, quantityUnit, quantityStep, tickSize, limits and maxLeverage",
        annotations(read_only_hint = true)
    )]
    async fn get_markets(&self) -> ToolResult {
        read_result(self.get_market_data("markets").await)
    }

    #[tool(
        description = "Get a market's mark and last price, executable bid/ask by order size, 24h change and next funding rate",
        annotations(read_only_hint = true)
    )]
    async fn get_ticker(&self, Parameters(GetTicker { market }): Parameters<GetTicker>) -> ToolResult {
        let query = [("instrument", market.instrument.as_str()), ("pair", &market.pair)];
        read_result(self.get_market_data(&with_query("perp/ticker", &query)).await)
    }

    #[tool(
        description = "Get a market's OHLC candles, newest first",
        annotations(read_only_hint = true)
    )]
    async fn get_candles(&self, Parameters(args): Parameters<GetCandles>) -> ToolResult {
        let range = json!(args.range);
        let limit = args.limit.to_string();
        let mut query = vec![
            ("instrument", args.market.instrument.as_str()),
            ("pair", &args.market.pair),
            ("range", range.as_str().expect("a unit variant serializes to a string")),
            ("limit", &limit),
        ];
        if let Some(cursor) = &args.cursor {
            query.push(("cursor[value]", cursor));
        }
        read_result(self.get_market_data(&with_query("perp/candles", &query)).await)
    }
}

#[tool_router(router = account_tools)]
impl LnMarketsServer {
    #[tool(
        description = "Get the account: balance in satoshis, synthetic USD balance and fee tier",
        annotations(read_only_hint = true)
    )]
    async fn get_account(&self) -> ToolResult {
        read_result(self.get("account").await)
    }

    #[tool(
        description = "List the user's isolated trades by status, newest first",
        annotations(read_only_hint = true)
    )]
    async fn list_trades(&self, Parameters(args): Parameters<ListTrades>) -> ToolResult {
        let limit = args.limit.to_string();
        let mut query = vec![("limit", limit.as_str())];
        if let Some(market) = &args.market {
            query.extend([("instrument", market.instrument.as_str()), ("pair", &market.pair)]);
        }
        if let Some(cursor) = &args.cursor {
            query.extend([("cursor[value]", cursor.value.as_str()), ("cursor[id]", &cursor.id)]);
        }
        read_result(self.get(&with_query(args.status.path(), &query)).await)
    }

    #[tool(
        description = "Get one trade in any state, by its id or by the client_id given to open_trade",
        annotations(read_only_hint = true)
    )]
    async fn get_trade(&self, Parameters(args): Parameters<GetTrade>) -> ToolResult {
        let (key, value) = args.key().map_err(|error| error.to_string())?;
        read_result(self.get(&with_query("perp/isolated/trade", &[(key, &value)])).await)
    }
}

#[tool_router(router = trade_tools)]
impl LnMarketsServer {
    #[tool(
        description = "Open an isolated trade",
        annotations(destructive_hint = true)
    )]
    async fn open_trade(
        &self,
        Parameters(args): Parameters<OpenTrade>,
        context: Context,
    ) -> ToolResult {
        let body = args.body().map_err(to_text)?;
        let action = async { Ok(args.summary(&self.quantity_unit(&args.market).await?)) };
        let approval = self.approve(&context, action).await?;
        self.send(approval, Method::POST, "perp/isolated/trade", Some(&body)).await
    }

    #[tool(
        description = "Close a running trade at the current price",
        annotations(destructive_hint = true)
    )]
    async fn close_trade(
        &self,
        Parameters(TradeRef { id, market }): Parameters<TradeRef>,
        context: Context,
    ) -> ToolResult {
        let action = "Close at the current price".to_owned();
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let body = trade_key(&id, &market);
        self.send(approval, Method::POST, "perp/isolated/trade/close", Some(&body)).await
    }

    #[tool(
        description = "Cancel an open trade: a limit order not filled yet",
        annotations(destructive_hint = true)
    )]
    async fn cancel_trade(
        &self,
        Parameters(TradeRef { id, market }): Parameters<TradeRef>,
        context: Context,
    ) -> ToolResult {
        let action = "Cancel the order".to_owned();
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let body = trade_key(&id, &market);
        self.send(approval, Method::POST, "perp/isolated/trade/cancel", Some(&body)).await
    }

    #[tool(
        description = "Set the stop loss of an open or running trade, fixed or trailing",
        annotations(destructive_hint = true, idempotent_hint = true)
    )]
    async fn update_stoploss(
        &self,
        Parameters(UpdateStoploss { id, market, stoploss }): Parameters<UpdateStoploss>,
        context: Context,
    ) -> ToolResult {
        let action = format!("Set the stop loss: {stoploss}");
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let mut body = trade_key(&id, &market);
        body["stoploss"] = json!(stoploss);
        self.send(approval, Method::PUT, "perp/isolated/trade/stoploss", Some(&body)).await
    }

    #[tool(
        description = "Set the take profit price of an open or running trade",
        annotations(destructive_hint = true, idempotent_hint = true)
    )]
    async fn update_takeprofit(
        &self,
        Parameters(UpdateTakeprofit { id, market, price }): Parameters<UpdateTakeprofit>,
        context: Context,
    ) -> ToolResult {
        let action = format!("Set the take profit: {price} USD");
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let mut body = trade_key(&id, &market);
        body["value"] = json!(price);
        self.send(approval, Method::PUT, "perp/isolated/trade/takeprofit", Some(&body)).await
    }

    #[tool(
        description = "Remove the stop loss of an open or running trade",
        annotations(destructive_hint = true, idempotent_hint = true)
    )]
    async fn remove_stoploss(
        &self,
        Parameters(TradeRef { id, market }): Parameters<TradeRef>,
        context: Context,
    ) -> ToolResult {
        let action = "Remove the stop loss".to_owned();
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let path = trade_query("perp/isolated/trade/stoploss", &id, &market);
        self.send(approval, Method::DELETE, &path, None).await
    }

    #[tool(
        description = "Remove the take profit of an open or running trade",
        annotations(destructive_hint = true, idempotent_hint = true)
    )]
    async fn remove_takeprofit(
        &self,
        Parameters(TradeRef { id, market }): Parameters<TradeRef>,
        context: Context,
    ) -> ToolResult {
        let action = "Remove the take profit".to_owned();
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let path = trade_query("perp/isolated/trade/takeprofit", &id, &market);
        self.send(approval, Method::DELETE, &path, None).await
    }

    #[tool(
        description = "Move satoshis from the balance to a running trade's margin. Lowers its leverage and moves its liquidation price away",
        annotations(destructive_hint = true)
    )]
    async fn add_margin(
        &self,
        Parameters(MoveMargin { id, market, amount_sats }): Parameters<MoveMargin>,
        context: Context,
    ) -> ToolResult {
        let action = format!("Add {amount_sats} sats of margin, from the balance");
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let mut body = trade_key(&id, &market);
        body["amount"] = json!(amount_sats);
        self.send(approval, Method::POST, "perp/isolated/trade/add-margin", Some(&body)).await
    }

    #[tool(
        description = "Move satoshis from a running trade back to the balance, from its P&L first, then its margin. Raises its leverage",
        annotations(destructive_hint = true)
    )]
    async fn cash_in(
        &self,
        Parameters(MoveMargin { id, market, amount_sats }): Parameters<MoveMargin>,
        context: Context,
    ) -> ToolResult {
        let action = format!("Move {amount_sats} sats from the trade to the balance (raises its leverage)");
        let approval = self.approve_on_trade(&context, &id, action).await?;
        let mut body = trade_key(&id, &market);
        body["amount"] = json!(amount_sats);
        self.send(approval, Method::POST, "perp/isolated/trade/cash-in", Some(&body)).await
    }
}

#[tool_router(router = funding_tools)]
impl LnMarketsServer {
    #[tool(
        description = "Create a Lightning invoice the user can pay to deposit satoshis. Moves no funds by itself",
        annotations(destructive_hint = false)
    )]
    async fn deposit(&self, Parameters(Deposit { amount_sats }): Parameters<Deposit>) -> ToolResult {
        self.require_key()?;
        let body = json!({ "amount": amount_sats });
        let approval = Approval::not_needed();
        self.send(approval, Method::POST, "account/deposit/lightning", Some(&body)).await
    }

    #[tool(
        description = "Pay a Lightning invoice from the account balance",
        annotations(destructive_hint = true)
    )]
    async fn withdraw(
        &self,
        Parameters(Withdraw { invoice }): Parameters<Withdraw>,
        context: Context,
    ) -> ToolResult {
        let Invoice { bolt11, amount_sats } = invoice;
        let action = async {
            Ok(format!("Withdraw {amount_sats} sats, plus routing fees\nInvoice: {bolt11}"))
        };
        let approval = self.approve(&context, action).await?;
        let body = json!({ "invoice": bolt11 });
        self.send(approval, Method::POST, "account/withdraw/lightning", Some(&body)).await
    }
}

#[tool_handler(router = self.router)]
impl ServerHandler for LnMarketsServer {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("lnmarkets", env!("CARGO_PKG_VERSION")))
            .with_instructions(INSTRUCTIONS)
    }

    /// 2026-07-28 replaces server-to-client requests, which asking for approval relies on.
    fn supported_protocol_versions(&self) -> std::borrow::Cow<'static, [ProtocolVersion]> {
        ProtocolVersion::known_up_to(&ProtocolVersion::V_2025_11_25).into()
    }
}
