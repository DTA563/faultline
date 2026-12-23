use globset::{Glob, GlobMatcher};
use http::Method;

use crate::config::{ConfigError, FaultActionConfig};

#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub name: String,
    pub method: Option<Method>,
    pub path_pattern: String,
    matcher: GlobMatcher,
    pub probability: f64,
    pub action: FaultActionConfig,
}

impl CompiledRule {
    pub fn new(
        name: String,
        method: Option<Method>,
        path_pattern: String,
        probability: f64,
        action: FaultActionConfig,
    ) -> Result<Self, ConfigError> {
        let glob = Glob::new(&path_pattern).map_err(|source| ConfigError::InvalidGlob {
            rule: name.clone(),
            pattern: path_pattern.clone(),
            source,
        })?;

        Ok(Self {
            name,
            method,
            path_pattern,
            matcher: glob.compile_matcher(),
            probability,
            action,
        })
    }

    pub fn matches(&self, method: &Method, path: &str) -> bool {
        if let Some(expected) = &self.method {
            if expected != method {
                return false;
            }
        }
        self.matcher.is_match(path)
    }
}

#[derive(Debug, Clone)]
pub struct RuleMatcher {
    rules: Vec<CompiledRule>,
}

impl RuleMatcher {
    pub fn new(rules: Vec<CompiledRule>) -> Self {
        Self { rules }
    }

    /// Returns all matching rules in config order.
    ///
    /// Callers should pass `uri.path()` (excluding any query string).
    pub fn matching_rules(&self, method: &Method, path: &str) -> Vec<&CompiledRule> {
        self.rules
            .iter()
            .filter(|rule| rule.matches(method, path))
            .collect()
    }

    pub fn rules(&self) -> &[CompiledRule] {
        &self.rules
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(name: &str, method: Option<&str>, path: &str) -> CompiledRule {
        CompiledRule::new(
            name.to_string(),
            method.map(|m| Method::from_bytes(m.as_bytes()).unwrap()),
            path.to_string(),
            1.0,
            FaultActionConfig::DropConnection,
        )
        .unwrap()
    }

    #[test]
    fn matches_method_and_glob_in_config_order() {
        let matcher = RuleMatcher::new(vec![
            rule("slow_checkout", Some("POST"), "/api/checkout/*"),
            rule("rate_storm", None, "/api/*"),
            rule("exact_orders", Some("GET"), "/api/orders"),
        ]);

        let checkout: Vec<&str> = matcher
            .matching_rules(&Method::POST, "/api/checkout/123")
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(checkout, vec!["slow_checkout", "rate_storm"]);

        let nested: Vec<&str> = matcher
            .matching_rules(&Method::POST, "/api/checkout/123/pay")
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(nested, vec!["slow_checkout", "rate_storm"]);

        let get_checkout: Vec<&str> = matcher
            .matching_rules(&Method::GET, "/api/checkout/123")
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(get_checkout, vec!["rate_storm"]);

        let orders: Vec<&str> = matcher
            .matching_rules(&Method::GET, "/api/orders")
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(orders, vec!["rate_storm", "exact_orders"]);

        let orders_sub: Vec<&str> = matcher
            .matching_rules(&Method::GET, "/api/orders/1")
            .into_iter()
            .map(|r| r.name.as_str())
            .collect();
        assert_eq!(orders_sub, vec!["rate_storm"]);
    }

    #[test]
    fn excludes_query_string_when_caller_passes_path() {
        let matcher = RuleMatcher::new(vec![rule("exact_orders", Some("GET"), "/api/orders")]);
        let uri: http::Uri = "/api/orders?page=2&limit=50".parse().unwrap();
        let hits = matcher.matching_rules(&Method::GET, uri.path());
        assert_eq!(hits.len(), 1);
        assert_eq!(hits[0].name, "exact_orders");
    }
}
