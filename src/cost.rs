use crate::{capture, Result};
use serde::Serialize;
use serde_json::Value;
use std::process::Command;

pub const DEFAULT_BUDGET: f64 = 0.49;
/// Ceiling for an explicit `--budget-usd`; the default stays at `DEFAULT_BUDGET`.
pub const MAX_BUDGET: f64 = 1.0;
#[derive(Debug, Clone, Serialize)]
pub struct Rate {
    pub input_per_million: f64,
    pub output_per_million: f64,
    pub request_usd: f64,
    pub min_prompt_tokens: usize,
}
#[derive(Debug, Clone, Serialize)]
pub struct Price {
    pub model: String,
    pub assumed: bool,
    pub source: String,
    pub rates: Vec<Rate>,
}
#[derive(Debug, Clone, Serialize)]
pub struct Estimate {
    pub model: String,
    pub input_bytes: usize,
    pub estimated_input_tokens: usize,
    pub max_output_tokens: usize,
    pub estimated_usd: f64,
    pub price: Price,
}
fn number(value: &Value) -> Option<f64> {
    value
        .as_str()
        .and_then(|s| s.parse::<f64>().ok())
        .or_else(|| value.as_f64())
        .filter(|n| n.is_finite() && *n >= 0.0)
}
fn rate(value: &Value, min_prompt_tokens: usize) -> Result<Rate> {
    Ok(Rate {
        input_per_million: number(&value["prompt"]).ok_or("missing/nonpositive price metadata")?
            * 1_000_000.0,
        output_per_million: number(&value["completion"])
            .ok_or("missing/nonpositive price metadata")?
            * 1_000_000.0,
        request_usd: if value["request"].is_null() {
            0.0
        } else {
            number(&value["request"]).ok_or("invalid request fee")?
        },
        min_prompt_tokens,
    })
}
impl Price {
    pub fn from_catalog(catalog: &Value, model: &str) -> Result<Self> {
        let item = catalog["data"]
            .as_array()
            .ok_or("invalid public model price catalog")?
            .iter()
            .find(|v| v["id"].as_str() == Some(model))
            .ok_or("selected model missing from public price catalog")?;
        if model == "typesafe/jev-router"
            && (number(&item["pricing"]["prompt"]).is_none()
                || number(&item["pricing"]["completion"]).is_none())
        {
            return Ok(Self{model:model.into(),assumed:true,source:"UNKNOWN Jev routing price: assumed $10/M input + $30/M output; estimate, not a billing cap".into(),rates:vec![Rate{input_per_million:10.0,output_per_million:30.0,request_usd:0.0,min_prompt_tokens:0}]});
        }
        let mut rates = vec![rate(&item["pricing"], 0)?];
        if let Some(overrides) = item["pricing"]["overrides"].as_array() {
            for tier in overrides {
                let threshold = tier["min_prompt_tokens"]
                    .as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or("invalid model price tier")?;
                rates.push(rate(tier, threshold)?);
            }
        }
        Ok(Self{model:model.into(),assumed:false,source:"OpenRouter public catalog; no cache discount; input byte bound selects eligible price tiers".into(),rates})
    }
    pub fn estimate(&self, system: &str, user: &str, max_output_tokens: usize) -> Result<Estimate> {
        let bytes = system
            .len()
            .checked_add(user.len())
            .ok_or("request size overflow")?;
        self.estimate_bytes(bytes, max_output_tokens)
    }
    pub fn estimate_bytes(&self, bytes: usize, max_output_tokens: usize) -> Result<Estimate> {
        if bytes > 180_000 {
            return Err(
                "request exceeds compact input bound; split the PR set; no paid request sent"
                    .into(),
            );
        }
        let tokens = bytes.div_ceil(3) + 512;
        let bound = bytes + 1024;
        let request_fee = self.rates.iter().map(|r| r.request_usd).fold(0.0, f64::max);
        let cost = self
            .rates
            .iter()
            .filter(|r| r.min_prompt_tokens <= bound)
            .map(|r| {
                (tokens as f64 * r.input_per_million
                    + max_output_tokens as f64 * r.output_per_million)
                    / 1_000_000.0
                    + request_fee
            })
            .fold(0.0, f64::max);
        let estimated_usd = (cost * 1.25 * 1_000_000.0).ceil() / 1_000_000.0;
        Ok(Estimate {
            model: self.model.clone(),
            input_bytes: bytes,
            estimated_input_tokens: tokens,
            max_output_tokens,
            estimated_usd,
            price: self.clone(),
        })
    }
}
fn fetch_catalog(url: &str) -> Result<Value> {
    let config = format!("url = \"{url}\"\nrequest = \"GET\"\nconnect-timeout = 10\nmax-time = 20\nmax-filesize = 8388608\nproto = \"=https\"\ntlsv1.2\nsilent\nwrite-out = \"\\n%{{http_code}}\"\n");
    let mut command = Command::new("curl");
    command.args(["--disable", "--config", "-"]).env_clear();
    if let Some(path) = std::env::var_os("PATH") {
        command.env("PATH", path);
    }
    let bytes = capture(&mut command, Some(config.as_bytes()), 8 * 1024 * 1024)?;
    let raw = String::from_utf8(bytes).map_err(|_| "price catalog is not UTF-8")?;
    let (body, status) = raw
        .trim_end()
        .rsplit_once('\n')
        .ok_or("missing price catalog status")?;
    if status != "200" {
        return Err("public price lookup failed; no paid request sent".into());
    }
    serde_json::from_str(body).map_err(|_| "invalid price catalog JSON".into())
}
pub fn catalog() -> Result<Value> {
    fetch_catalog("https://openrouter.ai/api/v1/models")
}
pub fn decisions_catalog() -> Result<Value> {
    fetch_catalog("https://openrouter.ai/api/v1/models?output_modalities=decisions")
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn unknown_router_price_is_never_zero_or_a_guarantee() {
        let price=Price::from_catalog(&json!({"data":[{"id":"typesafe/jev-router","pricing":{"prompt":"-1","completion":"-1"}}]}),"typesafe/jev-router").unwrap();
        let estimate = price.estimate("policy", "source", 1200).unwrap();
        assert!(price.assumed && estimate.estimated_usd > 0.04);
        assert!(price.source.contains("not a billing cap"));
    }
    #[test]
    fn known_prices_tiers_margin_and_invalid_metadata() {
        let catalog = json!({"data":[{"id":"a/b","pricing":{"prompt":"0.000002","completion":"0.00001","overrides":[{"min_prompt_tokens":1000,"prompt":"0.000004","completion":"0.000015"}]}}]});
        let p = Price::from_catalog(&catalog, "a/b").unwrap();
        let e = p.estimate("", "", 1000).unwrap();
        assert!((e.estimated_usd - 0.02131).abs() < 0.000002);
        assert!(p.estimate("", &"x".repeat(180001), 1000).is_err());
        assert!(Price::from_catalog(&catalog, "other/model").is_err());
        assert!(Price::from_catalog(
            &json!({"data":[{"id":"a/b","pricing":{"prompt":"NaN","completion":"1"}}]}),
            "a/b"
        )
        .is_err());
    }
    #[test]
    fn jev_decisions_price_is_exact_not_assumed() {
        let catalog = json!({"data":[{"id":"typesafe/jev-1.14","pricing":{"prompt":"0.000000042","completion":"0"}}]});
        let p = Price::from_catalog(&catalog, "typesafe/jev-1.14").unwrap();
        assert!(!p.assumed);
        let e = p.estimate_bytes(30_000, 0).unwrap();
        assert!(e.estimated_usd > 0.0 && e.estimated_usd < 0.002);
    }
}
