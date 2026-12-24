//! Tool arguments. The schema each client sees is derived from these types, so
//! the doc comments are what the model reads.

use std::fmt;

use anyhow::{bail, Result};
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// Market id `<instrument>:<pair>`, from get_markets
#[derive(Debug, Clone, PartialEq, Eq, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
#[schemars(inline, extend("examples" = ["inverse_perp:btc_usd", "quanto_perp:xau_usdt"]))]
pub struct MarketId {
    pub instrument: String,
    pub pair: String,
}

impl TryFrom<String> for MarketId {
    type Error = String;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        let is_name = |name: &str| {
            !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        };
        match id.split_once(':') {
            Some((instrument, pair)) if is_name(instrument) && is_name(pair) => Ok(Self {
                instrument: instrument.to_owned(),
                pair: pair.to_owned(),
            }),
            _ => Err("invalid market: use an `id` from get_markets, such as inverse_perp:btc_usd"
                .to_owned()),
        }
    }
}

impl fmt::Display for MarketId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}:{}", self.instrument, self.pair)
    }
}

/// A new unique id for this order, from letters, digits, `-` and `_`. Retry with
/// the same one: the API then refuses with CONFLICT instead of placing the order twice
#[derive(Debug, Clone, Serialize, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
#[schemars(inline, extend("pattern" = "^[A-Za-z0-9_-]{1,64}$"))]
pub struct ClientId(String);

impl TryFrom<String> for ClientId {
    type Error = &'static str;

    fn try_from(id: String) -> Result<Self, Self::Error> {
        let allowed = |c: char| c.is_ascii_alphanumeric() || c == '-' || c == '_';
        if (1..=64).contains(&id.len()) && id.chars().all(allowed) {
            Ok(Self(id))
        } else {
            Err("invalid client_id: use 1 to 64 letters, digits, `-` or `_`")
        }
    }
}

/// BOLT11 invoice with an amount from 1,000 to 10,000,000 sats
#[derive(Debug, Clone, Deserialize, JsonSchema)]
#[serde(try_from = "String")]
#[schemars(inline)]
pub struct Invoice {
    pub bolt11: String,
    pub amount_sats: u64,
}

impl TryFrom<String> for Invoice {
    type Error = &'static str;

    fn try_from(bolt11: String) -> Result<Self, Self::Error> {
        if !bolt11.chars().all(|c| c.is_ascii_alphanumeric()) {
            return Err("invalid Lightning invoice");
        }
        let amount_sats =
            invoice_sats(&bolt11).ok_or("invalid Lightning invoice, or one without an amount")?;
        Ok(Self { bolt11, amount_sats })
    }
}

/// The amount in the readable part of a BOLT11 invoice, `ln<network><amount><multiplier>1`,
/// rounded up to the satoshi.
fn invoice_sats(bolt11: &str) -> Option<u64> {
    const PICOBTC_PER_SAT: u64 = 10_000;

    let bolt11 = bolt11.to_ascii_lowercase();
    let (readable, _) = bolt11.rsplit_once('1')?;
    let amount = ["lnbcrt", "lntbs", "lnbc", "lntb"]
        .iter()
        .find_map(|network| readable.strip_prefix(network))?;
    let (digits, picobtc) = match amount.chars().last()? {
        'm' => (&amount[..amount.len() - 1], 1_000_000_000),
        'u' => (&amount[..amount.len() - 1], 1_000_000),
        'n' => (&amount[..amount.len() - 1], 1_000),
        'p' => (&amount[..amount.len() - 1], 1),
        _ => (amount, 1_000_000_000_000),
    };
    if !digits.chars().all(|c| c.is_ascii_digit()) {
        return None;
    }
    let sats = digits.parse::<u64>().ok()?.checked_mul(picobtc)?.div_ceil(PICOBTC_PER_SAT);
    (sats > 0).then_some(sats)
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetTicker {
    pub market: MarketId,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[schemars(inline)]
pub enum CandleRange {
    #[serde(rename = "1m")]
    M1,
    #[serde(rename = "3m")]
    M3,
    #[serde(rename = "5m")]
    M5,
    #[serde(rename = "10m")]
    M10,
    #[serde(rename = "15m")]
    M15,
    #[serde(rename = "30m")]
    M30,
    #[serde(rename = "45m")]
    M45,
    #[serde(rename = "1h")]
    H1,
    #[serde(rename = "2h")]
    H2,
    #[serde(rename = "3h")]
    H3,
    #[serde(rename = "4h")]
    H4,
    #[serde(rename = "1d")]
    D1,
    #[serde(rename = "1w")]
    W1,
    #[serde(rename = "1month")]
    Month1,
    #[serde(rename = "3months")]
    Month3,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetCandles {
    pub market: MarketId,
    /// Candle resolution
    pub range: CandleRange,
    /// Number of candles, newest first
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    pub limit: u16,
    /// `nextCursor.value` of the previous page
    pub cursor: Option<String>,
}

const fn default_limit() -> u16 {
    50
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum TradeStatus {
    /// Limit orders not filled yet
    Open,
    /// Active positions
    Running,
    Closed,
    Canceled,
}

impl TradeStatus {
    pub const fn path(self) -> &'static str {
        match self {
            Self::Open => "perp/isolated/trades/open",
            Self::Running => "perp/isolated/trades/running",
            Self::Closed => "perp/isolated/trades/closed",
            Self::Canceled => "perp/isolated/trades/canceled",
        }
    }
}

/// The `nextCursor` of the previous page
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct TradeCursor {
    pub value: String,
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ListTrades {
    pub status: TradeStatus,
    /// Only this market; every market when omitted
    pub market: Option<MarketId>,
    /// Page size. Closed and canceled trades only: open and running ones all come at once
    #[serde(default = "default_limit")]
    #[schemars(range(min = 1, max = 1000))]
    pub limit: u16,
    /// Closed and canceled trades only
    pub cursor: Option<TradeCursor>,
}

/// Pass exactly one of the two ids
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct GetTrade {
    pub id: Option<String>,
    /// The client_id given to open_trade
    pub client_id: Option<String>,
}

impl GetTrade {
    pub fn key(self) -> Result<(&'static str, String)> {
        match (self.id, self.client_id) {
            (Some(id), None) => Ok(("id", id)),
            (None, Some(client_id)) => Ok(("clientId", client_id)),
            _ => bail!("Pass exactly one of id or client_id"),
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum TradeSide {
    /// Long
    Buy,
    /// Short
    Sell,
}

impl TradeSide {
    const fn position(self) -> &'static str {
        match self {
            Self::Buy => "long",
            Self::Sell => "short",
        }
    }
}

#[derive(Debug, Clone, Copy, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum TradeType {
    /// Fills now. Omit price
    Market,
    /// Waits for price
    Limit,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
#[schemars(inline)]
pub enum StoplossMode {
    /// `value` is the stop price in USD
    Fixed,
    /// `value` is the trailing distance as a fraction of the price: 0.05 is 5%
    Trailing,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[schemars(inline)]
pub struct Stoploss {
    pub mode: StoplossMode,
    pub value: f64,
}

impl fmt::Display for Stoploss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.mode {
            StoplossMode::Fixed => write!(f, "{} USD", self.value),
            StoplossMode::Trailing => {
                let percent = (self.value * 1e6).round() / 1e4;
                write!(f, "trailing by {percent}% of the price")
            }
        }
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct OpenTrade {
    pub market: MarketId,
    pub side: TradeSide,
    pub r#type: TradeType,
    /// Limit price in USD. Required for a limit trade, forbidden for a market one
    pub price: Option<f64>,
    /// Size in the market's `quantityUnit` (USD on inverse_perp:btc_usd, ounces on
    /// quanto_perp:xau_usdt), NOT satoshis. Pass either quantity or margin_sats
    pub quantity: Option<f64>,
    /// Margin to size the trade from, in satoshis. Pass either quantity or margin_sats
    pub margin_sats: Option<u64>,
    /// From 1 to the market's `maxLeverage`
    pub leverage: f64,
    pub stoploss: Option<Stoploss>,
    /// Take profit price in USD
    pub takeprofit: Option<f64>,
    pub client_id: ClientId,
}

impl OpenTrade {
    pub fn body(&self) -> Result<Value> {
        let mut body = json!({
            "instrument": self.market.instrument,
            "pair": self.market.pair,
            "side": self.side,
            "leverage": self.leverage,
            "clientId": self.client_id,
        });

        match (self.r#type, self.price) {
            (TradeType::Market, None) => body["type"] = json!("market"),
            (TradeType::Limit, Some(price)) => {
                body["type"] = json!("limit");
                body["price"] = json!(price);
            }
            (TradeType::Market, Some(_)) => bail!("A market trade takes no price"),
            (TradeType::Limit, None) => bail!("A limit trade needs a price"),
        }

        match (self.quantity, self.margin_sats) {
            (Some(quantity), None) => body["quantity"] = json!(quantity),
            (None, Some(margin)) => body["margin"] = json!(margin),
            _ => bail!("Pass exactly one of quantity or margin_sats"),
        }

        if let Some(stoploss) = self.stoploss {
            body["stoploss"] = json!(stoploss);
        }
        if let Some(takeprofit) = self.takeprofit {
            body["takeprofit"] = json!(takeprofit);
        }

        Ok(body)
    }

    /// What the user approves. `quantity_unit` is the one of the market.
    pub fn summary(&self, quantity_unit: &str) -> String {
        let Self { market, leverage, .. } = self;
        let side = self.side.position();
        let price = match self.price {
            Some(price) => format!("limit at {price} USD"),
            None => "at the market price".to_owned(),
        };
        let size = match (self.quantity, self.margin_sats) {
            (Some(quantity), _) => format!("{quantity} {quantity_unit}"),
            (None, margin) => format!("from {} sats of margin", margin.unwrap_or_default()),
        };
        let stoploss = self.stoploss.map_or_else(|| "none".to_owned(), |s| s.to_string());
        let takeprofit =
            self.takeprofit.map_or_else(|| "none".to_owned(), |price| format!("{price} USD"));

        format!(
            "Open a {side} trade on {market}, {price}\n\
             Size: {size}, {leverage}x leverage\n\
             Stop loss: {stoploss}\n\
             Take profit: {takeprofit}\n\
             Order id: {}",
            self.client_id.0
        )
    }
}

/// The fields of a trade that let the user recognize it.
#[derive(Debug, Deserialize)]
pub struct TradeSummary {
    id: String,
    instrument: String,
    pair: String,
    side: TradeSide,
    leverage: f64,
    margin: i64,
    price: f64,
    /// 0 when there is none
    stoploss: f64,
    /// 0 when there is none
    takeprofit: f64,
    pl: Option<i64>,
}

impl fmt::Display for TradeSummary {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let side = self.side.position();
        write!(
            f,
            "Trade: {side} {}x on {}:{} at {} USD, margin {} sats",
            self.leverage, self.instrument, self.pair, self.price, self.margin
        )?;
        if let Some(pl) = self.pl {
            write!(f, ", P&L {pl:+} sats")?;
        }
        for (name, price) in [("stop loss", self.stoploss), ("take profit", self.takeprofit)] {
            if price > 0.0 {
                write!(f, ", {name} {price} USD")?;
            }
        }
        write!(f, "\nTrade id: {}", self.id)
    }
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct TradeRef {
    /// Trade id
    pub id: String,
    /// Market of the trade
    pub market: MarketId,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateStoploss {
    /// Trade id
    pub id: String,
    /// Market of the trade
    pub market: MarketId,
    pub stoploss: Stoploss,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpdateTakeprofit {
    /// Trade id
    pub id: String,
    /// Market of the trade
    pub market: MarketId,
    /// Take profit price in USD
    pub price: f64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct MoveMargin {
    /// Trade id
    pub id: String,
    /// Market of the trade
    pub market: MarketId,
    #[schemars(range(min = 1))]
    pub amount_sats: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Deposit {
    #[schemars(range(min = 1000))]
    pub amount_sats: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Withdraw {
    pub invoice: Invoice,
}

#[cfg(test)]
mod tests {
    use super::{invoice_sats, Stoploss, StoplossMode};

    #[test]
    fn a_trailing_distance_reads_as_a_clean_percentage() {
        for (value, shown) in [(0.07, "7%"), (0.29, "29%"), (0.001, "0.1%"), (0.0125, "1.25%")] {
            let stoploss = Stoploss { mode: StoplossMode::Trailing, value };
            assert_eq!(stoploss.to_string(), format!("trailing by {shown} of the price"));
        }
    }

    #[test]
    fn an_invoice_amount_is_read_in_sats() {
        for (invoice, sats) in [
            ("lnbc100m1pjxyz", Some(10_000_000)),
            ("LNBC25M1PJXYZ", Some(2_500_000)),
            ("lnbc13370n1pjufyndpp5p96", Some(1_337)),
            ("lntbs20u1pjxyz", Some(2_000)),
            ("lnbcrt11pjxyz", Some(100_000_000)),
            ("lnbc10010p1pjxyz", Some(2)),
            ("lnbc1pjxyz", None),
            ("lnbc+5u1pjxyz", None),
            ("lnbc99999999999m1pjxyz", None),
            ("bc1qxy2kgdygjrsqtzq2n0yrf2493p83kkfjhx0wlh", None),
        ] {
            assert_eq!(invoice_sats(invoice), sats, "{invoice}");
        }
    }
}
