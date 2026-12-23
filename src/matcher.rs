use std::collections::BTreeMap;
use std::str::FromStr;

use globset::{Glob, GlobMatcher};
use http::header::HeaderName;
use http::{HeaderMap, Method};
use serde_json::Value;

use crate::config::{ConfigError, FaultActionConfig};

/// Request attributes evaluated against rule matchers.
#[derive(Debug, Clone, Copy)]
pub struct RequestContext<'a> {
    pub method: &'a Method,
    pub path: &'a str,
    pub query: Option<&'a str>,
    pub headers: &'a HeaderMap,
    pub json_body: Option<&'a Value>,
}

#[derive(Debug, Clone)]
pub struct CompiledRule {
    pub name: String,
    pub method: Option<Method>,
    pub path_pattern: String,
    matcher: GlobMatcher,
    match_headers: Vec<(HeaderName, String, GlobMatcher)>,
    match_query: Vec<(String, String, GlobMatcher)>,
    match_json: Vec<(Vec<String>, String, String, GlobMatcher)>,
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
        Self::new_with_matchers(
            name,
            method,
            path_pattern,
            BTreeMap::new(),
            BTreeMap::new(),
            BTreeMap::new(),
            probability,
            action,
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_matchers(
        name: String,
        method: Option<Method>,
        path_pattern: String,
        headers: BTreeMap<String, String>,
        query: BTreeMap<String, String>,
        json: BTreeMap<String, String>,
        probability: f64,
        action: FaultActionConfig,
    ) -> Result<Self, ConfigError> {
        let glob = Glob::new(&path_pattern).map_err(|source| ConfigError::InvalidGlob {
            rule: name.clone(),
            pattern: path_pattern.clone(),
            source,
        })?;

        let mut match_headers = Vec::with_capacity(headers.len());
        for (raw_name, pattern) in headers {
            let header_name = HeaderName::from_str(raw_name.trim()).map_err(|_| {
                ConfigError::InvalidHeaderName {
                    rule: name.clone(),
                    name: raw_name.clone(),
                }
            })?;
            let compiled =
                Glob::new(&pattern).map_err(|source| ConfigError::InvalidMatchPattern {
                    rule: name.clone(),
                    field: format!("match_headers.{header_name}"),
                    pattern: pattern.clone(),
                    source,
                })?;
            match_headers.push((header_name, pattern, compiled.compile_matcher()));
        }

        let mut match_query = Vec::with_capacity(query.len());
        for (key, pattern) in query {
            let compiled =
                Glob::new(&pattern).map_err(|source| ConfigError::InvalidMatchPattern {
                    rule: name.clone(),
                    field: format!("match_query.{key}"),
                    pattern: pattern.clone(),
                    source,
                })?;
            match_query.push((key, pattern, compiled.compile_matcher()));
        }

        let mut match_json = Vec::with_capacity(json.len());
        for (dot_path, pattern) in json {
            let segments: Vec<String> = dot_path
                .split('.')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(ToString::to_string)
                .collect();
            let compiled =
                Glob::new(&pattern).map_err(|source| ConfigError::InvalidMatchPattern {
                    rule: name.clone(),
                    field: format!("match_json.{dot_path}"),
                    pattern: pattern.clone(),
                    source,
                })?;
            match_json.push((segments, dot_path, pattern, compiled.compile_matcher()));
        }

        Ok(Self {
            name,
            method,
            path_pattern,
            matcher: glob.compile_matcher(),
            match_headers,
            match_query,
            match_json,
            probability,
            action,
        })
    }

    pub fn has_header_match(&self) -> bool {
        !self.match_headers.is_empty()
    }

    pub fn has_query_match(&self) -> bool {
        !self.match_query.is_empty()
    }

    pub fn has_body_match(&self) -> bool {
        !self.match_json.is_empty()
    }

    /// Returns true if method, path, headers, and query matchers all succeed.
    /// Does not inspect any JSON body matcher.
    pub fn matches_metadata(
        &self,
        method: &Method,
        path: &str,
        query: Option<&str>,
        headers: &HeaderMap,
    ) -> bool {
        if let Some(expected) = &self.method {
            if expected != method {
                return false;
            }
        }
        if !self.matcher.is_match(path) {
            return false;
        }
        for (name, _raw, glob) in &self.match_headers {
            let any_match = headers
                .get_all(name)
                .iter()
                .filter_map(|v| v.to_str().ok())
                .any(|val| glob.is_match(val));
            if !any_match {
                return false;
            }
        }
        if !self.match_query.is_empty() {
            let pairs = parse_query_pairs(query.unwrap_or(""));
            for (key, _raw, glob) in &self.match_query {
                let any_match = pairs.iter().any(|(k, v)| k == key && glob.is_match(v));
                if !any_match {
                    return false;
                }
            }
        }
        true
    }

    /// Evaluates method, path, headers, query, and JSON body matchers using AND semantics.
    pub fn matches_context(&self, ctx: &RequestContext<'_>) -> bool {
        if !self.matches_metadata(ctx.method, ctx.path, ctx.query, ctx.headers) {
            return false;
        }
        if !self.match_json.is_empty() {
            let Some(root) = ctx.json_body else {
                return false;
            };
            for (segments, _dot_path, _raw, glob) in &self.match_json {
                let Some(val) = lookup_json_path(root, segments) else {
                    return false;
                };
                if !glob.is_match(&val) {
                    return false;
                }
            }
        }
        true
    }

    pub fn matches(&self, method: &Method, path: &str) -> bool {
        let empty = HeaderMap::new();
        let ctx = RequestContext {
            method,
            path,
            query: None,
            headers: &empty,
            json_body: None,
        };
        self.matches_context(&ctx)
    }
}

/// Parses an HTTP query string into decoded `(key, value)` pairs.
pub fn parse_query_pairs(query: &str) -> Vec<(String, String)> {
    if query.is_empty() {
        return Vec::new();
    }
    query
        .split('&')
        .filter(|part| !part.is_empty())
        .map(|part| match part.split_once('=') {
            Some((k, v)) => (percent_decode(k), percent_decode(v)),
            None => (percent_decode(part), String::new()),
        })
        .collect()
}

fn percent_decode(raw: &str) -> String {
    let bytes = raw.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Resolves a dot-separated path (supporting object keys and numeric array indices)
/// to a scalar string representation.
pub fn lookup_json_path(root: &Value, segments: &[String]) -> Option<String> {
    let mut current = root;
    for seg in segments {
        match current {
            Value::Object(map) => {
                current = map.get(seg)?;
            }
            Value::Array(items) => {
                let idx = seg.parse::<usize>().ok()?;
                current = items.get(idx)?;
            }
            _ => return None,
        }
    }
    match current {
        Value::String(s) => Some(s.clone()),
        Value::Number(n) => Some(n.to_string()),
        Value::Bool(b) => Some(b.to_string()),
        Value::Null => Some("null".to_string()),
        Value::Array(_) | Value::Object(_) => Some(current.to_string()),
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

    #[test]
    fn matches_headers_query_and_json_fields_with_and_semantics() {
        let compiled = CompiledRule::new_with_matchers(
            "vip_checkout".to_string(),
            Some(Method::POST),
            "/api/checkout/*".to_string(),
            BTreeMap::from([("X-Env".to_string(), "staging-*".to_string())]),
            BTreeMap::from([("region".to_string(), "eu-west".to_string())]),
            BTreeMap::from([
                ("user.tier".to_string(), "pro*".to_string()),
                ("items.0.sku".to_string(), "SKU-*".to_string()),
                ("express".to_string(), "true".to_string()),
            ]),
            1.0,
            FaultActionConfig::DropConnection,
        )
        .unwrap();

        let mut headers = HeaderMap::new();
        headers.insert("x-env", "staging-01".parse().unwrap());
        let json = serde_json::json!({
            "user": { "tier": "pro_annual" },
            "items": [{ "sku": "SKU-900" }],
            "express": true,
            "note": null
        });

        let ok_ctx = RequestContext {
            method: &Method::POST,
            path: "/api/checkout/pay",
            query: Some("region=eu%2Dwest&lang=en"),
            headers: &headers,
            json_body: Some(&json),
        };
        assert!(compiled.matches_context(&ok_ctx));

        let wrong_query = RequestContext {
            query: Some("region=us-east"),
            ..ok_ctx
        };
        assert!(!compiled.matches_context(&wrong_query));

        let missing_body = RequestContext {
            json_body: None,
            ..ok_ctx
        };
        assert!(!compiled.matches_context(&missing_body));
        assert!(compiled.matches_metadata(
            &Method::POST,
            "/api/checkout/pay",
            Some("region=eu%2Dwest"),
            &headers
        ));

        let wrong_json = serde_json::json!({
            "user": { "tier": "free" },
            "items": [{ "sku": "SKU-900" }],
            "express": true
        });
        let wrong_json_ctx = RequestContext {
            json_body: Some(&wrong_json),
            ..ok_ctx
        };
        assert!(!compiled.matches_context(&wrong_json_ctx));
    }
}
