use std::str::FromStr;

use clap::Args;

/// Service groups that can be exposed via MCP
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ServiceGroup {
    /// Market data (public, read-only)
    Market,
    /// Account and trades (authenticated, read-only)
    Account,
    /// Opening, closing and changing trades
    Trade,
    /// Lightning deposits and withdrawals
    Funding,
}

impl FromStr for ServiceGroup {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        match s {
            "market" => Ok(Self::Market),
            "account" => Ok(Self::Account),
            "trade" => Ok(Self::Trade),
            "funding" => Ok(Self::Funding),
            _ => Err(format!(
                "unknown service `{s}`: use market, account, trade, funding or all"
            )),
        }
    }
}

/// Service groups from a comma-separated list, or `all`
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Services(Vec<ServiceGroup>);

impl Services {
    pub fn iter(&self) -> impl Iterator<Item = ServiceGroup> + '_ {
        self.0.iter().copied()
    }
}

impl FromStr for Services {
    type Err = String;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let s = s.to_lowercase();
        let list = if s == "all" { "market,account,trade,funding" } else { &s };
        list.split(',')
            .map(|part| part.trim().parse())
            .collect::<Result<_, _>>()
            .map(Self)
    }
}

#[derive(Args)]
pub struct McpArgs {
    /// Service groups to expose (comma-separated or 'all')
    /// Available: market, account, trade, funding
    /// Default: market,account (read-only)
    #[arg(short = 's', long = "services", default_value = "market,account")]
    pub services: Services,

    /// Send trades and withdrawals without asking the user first.
    /// By default the server asks for approval through the MCP client, and
    /// refuses when the client cannot ask. Only the client's own tool approval
    /// is left with this flag.
    #[arg(long = "allow-dangerous")]
    pub allow_dangerous: bool,
}

#[cfg(test)]
mod tests {
    use super::{ServiceGroup, Services};

    #[test]
    fn a_misspelled_service_is_an_error() {
        assert_eq!(
            "market, trade".parse(),
            Ok(Services(vec![ServiceGroup::Market, ServiceGroup::Trade]))
        );
        assert!("market,trades".parse::<Services>().is_err());
    }
}
