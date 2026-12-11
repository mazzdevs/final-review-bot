use crate::cost::{self, Estimate, Price};
use crate::{capture, credential_check, save, save_json, Result, MAX_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

const ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";

#[derive(Debug, Default, Clone, Serialize)]
pub struct Meter {
    pub calls: usize,
    pub reported_cost_usd: f64,
    pub unpriced_calls: usize,
    pub total_tokens: u64,
    pub estimated_cost_usd: f64,
    pub committed_usd: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Receipt {
    pub requested_model: String,
    pub returned_model: String,
    pub finish_reason: String,
    pub reported_cost_usd: Option<f64>,
    pub total_tokens: Option<u64>,
    #[serde(default)]
    pub prompt_tokens: Option<u64>,
    #[serde(default)]
    pub completion_tokens: Option<u64>,
    #[serde(default)]
    pub reasoning_tokens: Option<u64>,
}

pub struct Reply {
    pub content: String,
    pub receipt: Receipt,
}

pub struct Router {
    key: String,
    pub meter: Meter,
    pub max_calls: usize,
    pub budget_target: f64,
    timeout_seconds: u64,
    pub dry_run: bool,
    catalog: Option<Value>,
    prices: HashMap<String, Price>,
    journal: Option<crate::journal::Journal>,
}

pub fn model_name(value: &str) -> bool {
    value.len() <= 160
        && value.contains('/')
        && value
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"/._:-".contains(&c))
}

pub fn summary_model(explicit: Option<&str>) -> Result<String> {
    let from_env = std::env::var("FINAL_REVIEW_MODEL").ok();
    let current = (std::env::var("PI_PROVIDER").as_deref() == Ok("openrouter"))
        .then(|| std::env::var("PI_MODEL").ok())
        .flatten();
    let model = explicit.map(str::to_owned).or(from_env).or(current).ok_or(
        "set --summary-model or FINAL_REVIEW_MODEL; current Flux model is not an OpenRouter model",
    )?;
    if !model_name(&model) {
        return Err("invalid OpenRouter model ID".into());
    }
    Ok(model)
}

fn quote(value: &str) -> String {
    let escaped = value
        .replace('\\', "\\\\")
        .replace('"', "\\\"")
        .replace('\n', "\\n")
        .replace('\r', "\\r")
        .replace('\t', "\\t");
    format!("\"{escaped}\"")
}

impl Router {
    pub fn from_env(
        max_calls: usize,
        budget_target: f64,
        timeout_seconds: u64,
        dry_run: bool,
    ) -> Result<Self> {
        if !(1..=40).contains(&max_calls)
            || !budget_target.is_finite()
            || budget_target <= 0.0
            || budget_target > cost::MAX_BUDGET
            || !(30..=1800).contains(&timeout_seconds)
        {
            return Err("invalid call limit, spending target or request timeout".into());
        }
        let key = if dry_run {
            String::new()
        } else {
            std::env::var("OPENROUTER_API_KEY").map_err(|_| "OPENROUTER_API_KEY is required")?
        };
        if !dry_run
            && (key.is_empty() || key.len() > 1024 || !key.bytes().all(|b| b.is_ascii_graphic()))
        {
            return Err(
                "OPENROUTER_API_KEY must be nonempty printable ASCII without whitespace".into(),
            );
        }
        Ok(Self {
            key,
            meter: Meter::default(),
            max_calls,
            budget_target,
            timeout_seconds,
            dry_run,
            catalog: None,
            prices: HashMap::new(),
            journal: None,
        })
    }
    pub fn start_journal(&mut self, directory: &Path) -> Result<()> {
        if self.journal.is_some() {
            return Err("run journal already started".into());
        }
        self.journal = Some(crate::journal::Journal::create(directory)?);
        self.event("run_started",json!({"tool_version":env!("CARGO_PKG_VERSION"),"dry_run":self.dry_run,"budget_usd":self.budget_target,"max_calls":self.max_calls,"source_inspection_only":true}))
    }
    pub fn event(&mut self, name: &str, data: Value) -> Result<()> {
        match &mut self.journal {
            Some(journal) => journal.record(name, data),
            None => Ok(()),
        }
    }
    pub fn estimate(
        &mut self,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: usize,
    ) -> Result<Estimate> {
        if !model_name(model) {
            return Err("invalid priced model ID".into());
        }
        if !self.prices.contains_key(model) {
            if self.catalog.is_none() {
                self.event("price_lookup_started", json!({"paid":false}))?;
                self.catalog = Some(cost::catalog()?);
                self.event("price_lookup_completed", json!({"paid":false}))?;
            }
            let price =
                Price::from_catalog(self.catalog.as_ref().ok_or("missing price catalog")?, model)?;
            self.prices.insert(model.into(), price);
        }
        self.prices
            .get(model)
            .ok_or("missing price")?
            .estimate(system, user, max_tokens)
    }
    pub fn preflight(&self, estimates: &[Estimate]) -> Result<()> {
        let needed = estimates.iter().map(|e| e.estimated_usd).sum::<f64>();
        if self.meter.calls + estimates.len() > self.max_calls
            || self.meter.committed_usd + needed > self.budget_target + 1e-9
        {
            return Err(format!("whole-plan estimate ${needed:.4} plus ${:.4} committed exceeds ${:.2} budget or call allowance; no next paid request sent; split the PR set or reduce context/output",self.meter.committed_usd,self.budget_target));
        }
        Ok(())
    }
    pub fn call(
        &mut self,
        directory: &Path,
        model: &str,
        system: &str,
        user: &str,
        max_tokens: usize,
        schema: Option<Value>,
    ) -> Result<Reply> {
        if self.dry_run {
            return Err("dry-run cannot dispatch paid requests".into());
        }
        let estimate = self.estimate(model, system, user, max_tokens)?;
        self.preflight(std::slice::from_ref(&estimate))?;
        if !model_name(model) || !(256..=16000).contains(&max_tokens) {
            return Err("invalid model or output-token limit".into());
        }
        credential_check(system)?;
        credential_check(user)?;
        let mut body = json!({"model": model, "max_completion_tokens": max_tokens, "usage": {"include": true}, "messages": [{"role":"system","content":system},{"role":"user","content":user}]});
        let structured = schema.is_some();
        if schema.is_none() {
            // Reasoning tokens count against the output limit and can leave the explanation empty.
            body["reasoning"] = json!({"effort":"low"});
        }
        if let Some(schema) = schema {
            body["temperature"] = json!(0);
            body["response_format"] = json!({"type":"json_schema","json_schema":{"name":"review_grade","strict":true,"schema":schema}});
        }
        self.meter.calls += 1;
        self.meter.estimated_cost_usd += estimate.estimated_usd;
        self.meter.committed_usd += estimate.estimated_usd;
        let number = self.meter.calls;
        save_json(
            &directory.join(format!("call-{number:02}-started.json")),
            &json!({"model":model,"max_output_tokens":max_tokens,"timeout_seconds":self.timeout_seconds,"automatic_retry":false,"billing_may_be_unknown_on_failure":true,"estimate":estimate,"committed_usd":self.meter.committed_usd,"budget_usd":self.budget_target}),
        )?;
        let request_path = directory.join(format!("call-{number:02}-request.json"));
        save_json(&request_path, &body)?;
        let request_path = std::fs::canonicalize(request_path)
            .map_err(|_| "cannot resolve private request file")?;
        let config = format!("url = {url}\nrequest = \"POST\"\nheader = {authorization}\nheader = \"Content-Type: application/json\"\ndata-binary = {body}\nconnect-timeout = 10\nmax-time = {timeout}\nmax-filesize = {MAX_BYTES}\nproto = \"=https\"\nproto-redir = \"=https\"\ntlsv1.2\nsilent\nwrite-out = \"\\n%{{http_code}}\"\n", url=quote(ENDPOINT), authorization=quote(&format!("Authorization: Bearer {}",self.key)), body=quote(&format!("@{}",request_path.display())), timeout=self.timeout_seconds);
        let mut command = Command::new("curl");
        command.args(["--disable", "--config", "-"]).env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        self.event("model_request_started",json!({"call":number,"requested_model":model,"estimate":estimate,"committed_usd":self.meter.committed_usd,"timeout_seconds":self.timeout_seconds,"request_file":directory.join(format!("call-{number:02}-request.json")),"structured_grade":structured}))?;
        self.meter.unpriced_calls += 1;
        let bytes = match capture(&mut command, Some(config.as_bytes()), MAX_BYTES) {
            Ok(bytes) => bytes,
            Err(error) => {
                self.event(
                    "model_request_failed",
                    json!({"call":number,"error":error,"billing_unknown":true}),
                )?;
                return Err(error);
            }
        };
        let raw = String::from_utf8(bytes).map_err(|_| "OpenRouter response is not UTF-8")?;
        let (payload, code) = raw
            .trim_end()
            .rsplit_once('\n')
            .ok_or("missing OpenRouter HTTP status")?;
        if code != "200" {
            return Err(format!(
                "OpenRouter HTTP {}; response body suppressed; no retry",
                if code.len() == 3 && code.bytes().all(|b| b.is_ascii_digit()) {
                    code
                } else {
                    "unknown"
                }
            ));
        }
        let reply = parse_reply(payload, model)?;
        if let Some(cost) = reply.receipt.reported_cost_usd {
            self.meter.reported_cost_usd += cost;
            self.meter.committed_usd += (cost - estimate.estimated_usd).max(0.0);
            self.meter.unpriced_calls -= 1;
        }
        self.meter.total_tokens += reply.receipt.total_tokens.unwrap_or(0);
        save_json(
            &directory.join(format!("call-{number:02}-receipt.json")),
            &reply.receipt,
        )?;
        self.event("model_response_received",json!({"call":number,"receipt":reply.receipt,"receipt_file":directory.join(format!("call-{number:02}-receipt.json")),"committed_usd":self.meter.committed_usd}))?;
        credential_check(&reply.content)?;
        if reply.receipt.reported_cost_usd.is_none()
            || self.meter.committed_usd > self.budget_target + 1e-9
        {
            save(
                &directory.join(format!("call-{number:02}-overrun-response.txt")),
                reply.content.as_bytes(),
            )?;
            return Err("provider cost unknown or exceeded estimated budget; response saved privately, no further requests allowed".into());
        }
        if reply.content.trim().is_empty() {
            return Err(format!("model returned no text (finish_reason {}, reasoning_tokens {:?}); usage receipt saved; a reasoning model may have spent the whole output limit; no retry", reply.receipt.finish_reason, reply.receipt.reasoning_tokens));
        }
        Ok(reply)
    }
}

pub fn parse_reply(raw: &str, requested: &str) -> Result<Reply> {
    let value: Value =
        serde_json::from_str(raw).map_err(|_| "OpenRouter returned malformed JSON")?;
    if !value["error"].is_null() {
        return Err("OpenRouter returned an error; details suppressed".into());
    }
    let choices = value["choices"].as_array().ok_or("missing model choices")?;
    if choices.len() != 1 {
        return Err("expected exactly one model choice".into());
    }
    let choice = &choices[0];
    if !choice["error"].is_null() || !choice["message"]["refusal"].is_null() {
        return Err("model error or refusal".into());
    }
    let finish = choice["finish_reason"]
        .as_str()
        .ok_or("missing model finish reason")?;
    if !["stop", "length"].contains(&finish) {
        return Err("model did not complete normally".into());
    }
    let content = choice["message"]["content"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let cost = value
        .pointer("/usage/cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0);
    Ok(Reply {
        content,
        receipt: Receipt {
            requested_model: requested.into(),
            returned_model: value["model"]
                .as_str()
                .ok_or("missing returned model ID")?
                .into(),
            finish_reason: finish.into(),
            reported_cost_usd: cost,
            total_tokens: value.pointer("/usage/total_tokens").and_then(Value::as_u64),
            prompt_tokens: value
                .pointer("/usage/prompt_tokens")
                .and_then(Value::as_u64),
            completion_tokens: value
                .pointer("/usage/completion_tokens")
                .and_then(Value::as_u64),
            reasoning_tokens: value
                .pointer("/usage/completion_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64),
        },
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reply_requires_real_text_and_finish() {
        for bad in [
            "{}",
            "not json",
            r#"{"error":{"message":"secret"}}"#,
            r#"{"choices":[]}"#,
        ] {
            assert!(parse_reply(bad, "a/b").is_err());
        }
        let value = json!({"model":"actual/model","choices":[{"finish_reason":"length","message":{"content":"partial"}}],"usage":{"cost":0.12,"total_tokens":12}});
        let reply = parse_reply(&value.to_string(), "typesafe/jev-router").unwrap();
        assert_eq!(reply.receipt.finish_reason, "length");
        assert_eq!(reply.receipt.reported_cost_usd, Some(0.12));
    }
    #[test]
    fn empty_text_keeps_the_usage_receipt() {
        let value = json!({"model":"actual/model","choices":[{"finish_reason":"length","message":{"content":null}}],"usage":{"cost":0.01,"total_tokens":3000,"prompt_tokens":100,"completion_tokens":2900,"completion_tokens_details":{"reasoning_tokens":2900}}});
        let reply = parse_reply(&value.to_string(), "google/gemini-4-neon").unwrap();
        assert!(reply.content.is_empty());
        assert_eq!(reply.receipt.reported_cost_usd, Some(0.01));
        assert_eq!(reply.receipt.reasoning_tokens, Some(2900));
        assert_eq!(reply.receipt.total_tokens, Some(3000));
    }
    #[test]
    fn config_escaping_does_not_allow_new_directives() {
        assert_eq!(quote("a\n\"b\\"), "\"a\\n\\\"b\\\\\"");
    }
    #[test]
    fn model_ids_are_not_commands_or_urls() {
        assert!(model_name("typesafe/jev-router"));
        assert!(!model_name("a/b\nurl=evil"));
        assert!(!model_name("$(exec)"));
    }
}
