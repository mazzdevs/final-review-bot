use crate::cost::{self, Estimate, Price};
use crate::{capture, credential_check, save, save_json, Result, MAX_BYTES};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

const ENDPOINT: &str = "https://openrouter.ai/api/v1/chat/completions";
const DECISIONS_ENDPOINT: &str = "https://openrouter.ai/api/alpha/decisions";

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
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub upstream_cost_usd: Option<f64>,
}

pub struct Reply {
    pub content: String,
    pub receipt: Receipt,
}

pub struct DecisionReply {
    pub raw: String,
    pub answers: serde_json::Map<String, Value>,
    pub receipt: Receipt,
}

#[derive(Debug, Clone)]
pub struct ChoiceDecision {
    pub choice: String,
    pub probability: Option<f64>,
    pub confidence: Option<f64>,
    pub probabilities: Vec<(String, f64)>,
}

#[derive(Debug, Clone)]
pub struct ScoreDecision {
    pub score: f64,
    pub rounded: u8,
    pub confidence: Option<f64>,
}

impl ChoiceDecision {
    pub fn parse(
        answers: &serde_json::Map<String, Value>,
        key: &str,
        allowed: &[&str],
    ) -> Result<Self> {
        let answer = answers
            .get(key)
            .ok_or_else(|| format!("decisions response omitted question '{key}'"))?;
        match answer["type"].as_str() {
            Some("refusal") => {
                return Err(format!(
                    "decisions model refused question '{key}'; fail closed"
                ))
            }
            Some("choice") => {}
            _ => {
                return Err(format!(
                    "decisions question '{key}' returned unexpected answer type"
                ))
            }
        }
        let choice = answer["choice"]
            .as_str()
            .filter(|c| allowed.contains(c))
            .ok_or_else(|| format!("decisions question '{key}' returned an invalid choice"))?
            .to_owned();
        let mut probabilities = Vec::new();
        if let Some(map) = answer["probabilities"].as_object() {
            for &option in allowed {
                if let Some(p) = map
                    .get(option)
                    .and_then(Value::as_f64)
                    .filter(|n| n.is_finite())
                {
                    probabilities.push((option.into(), p));
                }
            }
        }
        let probability = probabilities
            .iter()
            .find(|(k, _)| k == &choice)
            .map(|(_, p)| *p);
        let confidence = answer["confidence"].as_f64().filter(|n| n.is_finite());
        Ok(Self {
            choice,
            probability,
            confidence,
            probabilities,
        })
    }
    pub fn format_summary(&self) -> String {
        let mut parts = Vec::new();
        if let Some(p) = self.probability {
            parts.push(format!("p={p:.2}"));
        }
        if let Some(c) = self.confidence {
            parts.push(format!("conf={c:.2}"));
        }
        if !self.probabilities.is_empty() {
            let dist = self
                .probabilities
                .iter()
                .map(|(k, v)| format!("{k}={v:.2}"))
                .collect::<Vec<_>>()
                .join(", ");
            parts.push(dist);
        }
        if parts.is_empty() {
            self.choice.clone()
        } else {
            format!("{} ({})", self.choice, parts.join("; "))
        }
    }
}

impl ScoreDecision {
    pub fn parse(
        answers: &serde_json::Map<String, Value>,
        key: &str,
        max_index: u8,
    ) -> Result<Self> {
        let answer = answers
            .get(key)
            .ok_or_else(|| format!("decisions response omitted question '{key}'"))?;
        match answer["type"].as_str() {
            Some("refusal") => {
                return Err(format!(
                    "decisions model refused question '{key}'; fail closed"
                ))
            }
            Some("score") => {}
            _ => {
                return Err(format!(
                    "decisions question '{key}' returned unexpected answer type"
                ))
            }
        }
        let score = answer["score"]
            .as_f64()
            .filter(|n| n.is_finite() && *n >= 0.0 && *n <= f64::from(max_index))
            .ok_or_else(|| format!("decisions question '{key}' returned an out-of-range score"))?;
        let rounded = score.round().clamp(0.0, f64::from(max_index)) as u8;
        let confidence = answer["confidence"].as_f64().filter(|n| n.is_finite());
        Ok(Self {
            score,
            rounded,
            confidence,
        })
    }
}

pub struct Router {
    key: String,
    pub meter: Meter,
    pub max_calls: usize,
    pub budget_target: f64,
    timeout_seconds: u64,
    pub dry_run: bool,
    catalog: Option<Value>,
    decisions_catalog: Option<Value>,
    prices: HashMap<String, Price>,
    decision_prices: HashMap<String, Price>,
    journal: Option<crate::journal::Journal>,
}

pub fn model_name(value: &str) -> bool {
    let trimmed = value.strip_prefix('~').unwrap_or(value);
    !trimmed.is_empty()
        && value.len() <= 160
        && trimmed.contains('/')
        && trimmed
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
            decisions_catalog: None,
            prices: HashMap::new(),
            decision_prices: HashMap::new(),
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
    pub fn estimate_decisions(
        &mut self,
        model: &str,
        state: &Value,
        questions: &Value,
    ) -> Result<Estimate> {
        if !model_name(model) {
            return Err("invalid priced model ID".into());
        }
        if !self.decision_prices.contains_key(model) {
            if self.decisions_catalog.is_none() {
                self.event(
                    "price_lookup_started",
                    json!({"paid":false,"api":"decisions"}),
                )?;
                self.decisions_catalog = Some(cost::decisions_catalog()?);
                self.event(
                    "price_lookup_completed",
                    json!({"paid":false,"api":"decisions"}),
                )?;
            }
            let price = Price::from_catalog(
                self.decisions_catalog
                    .as_ref()
                    .ok_or("missing decisions price catalog")?,
                model,
            )?;
            self.decision_prices.insert(model.into(), price);
        }
        let payload =
            serde_json::to_string(&json!({"model":model,"state":state,"questions":questions}))
                .map_err(|_| "cannot serialize decisions request")?;
        self.decision_prices
            .get(model)
            .ok_or("missing decisions price")?
            .estimate_bytes(payload.len(), 256)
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
    fn dispatch(
        &mut self,
        directory: &Path,
        url: &str,
        body: &Value,
        estimate: &Estimate,
        api: &str,
        structured: bool,
    ) -> Result<(usize, String)> {
        self.meter.calls += 1;
        self.meter.estimated_cost_usd += estimate.estimated_usd;
        self.meter.committed_usd += estimate.estimated_usd;
        let number = self.meter.calls;
        save_json(
            &directory.join(format!("call-{number:02}-started.json")),
            &json!({"api":api,"model":estimate.model,"max_output_tokens":estimate.max_output_tokens,"timeout_seconds":self.timeout_seconds,"automatic_retry":false,"billing_may_be_unknown_on_failure":true,"estimate":estimate,"committed_usd":self.meter.committed_usd,"budget_usd":self.budget_target}),
        )?;
        let request_path = directory.join(format!("call-{number:02}-request.json"));
        save_json(&request_path, body)?;
        let request_path = std::fs::canonicalize(request_path)
            .map_err(|_| "cannot resolve private request file")?;
        let config = format!("url = {url}\nrequest = \"POST\"\nheader = {authorization}\nheader = \"Content-Type: application/json\"\ndata-binary = {body}\nconnect-timeout = 10\nmax-time = {timeout}\nmax-filesize = {MAX_BYTES}\nproto = \"=https\"\nproto-redir = \"=https\"\ntlsv1.2\nsilent\nwrite-out = \"\\n%{{http_code}}\"\n", url=quote(url), authorization=quote(&format!("Authorization: Bearer {}",self.key)), body=quote(&format!("@{}",request_path.display())), timeout=self.timeout_seconds);
        let mut command = Command::new("curl");
        command.args(["--disable", "--config", "-"]).env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        self.event("model_request_started",json!({"call":number,"api":api,"requested_model":estimate.model,"estimate":estimate,"committed_usd":self.meter.committed_usd,"timeout_seconds":self.timeout_seconds,"request_file":directory.join(format!("call-{number:02}-request.json")),"structured_grade":structured}))?;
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
        Ok((number, payload.to_owned()))
    }
    fn record_receipt(
        &mut self,
        directory: &Path,
        number: usize,
        estimate: &Estimate,
        receipt: &Receipt,
        raw_text: &str,
    ) -> Result<()> {
        if let Some(cost) = receipt.reported_cost_usd {
            self.meter.reported_cost_usd += cost;
            self.meter.committed_usd += (cost - estimate.estimated_usd).max(0.0);
            self.meter.unpriced_calls -= 1;
        }
        self.meter.total_tokens += receipt.total_tokens.unwrap_or(0);
        save_json(
            &directory.join(format!("call-{number:02}-receipt.json")),
            receipt,
        )?;
        self.event("model_response_received",json!({"call":number,"receipt":receipt,"receipt_file":directory.join(format!("call-{number:02}-receipt.json")),"committed_usd":self.meter.committed_usd}))?;
        credential_check(raw_text)?;
        if receipt.reported_cost_usd.is_none()
            || self.meter.committed_usd > self.budget_target + 1e-9
        {
            save(
                &directory.join(format!("call-{number:02}-overrun-response.txt")),
                raw_text.as_bytes(),
            )?;
            return Err("provider cost unknown or exceeded estimated budget; response saved privately, no further requests allowed".into());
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
        let (number, payload) =
            self.dispatch(directory, ENDPOINT, &body, &estimate, "chat", structured)?;
        let reply = parse_reply(&payload, model)?;
        self.record_receipt(directory, number, &estimate, &reply.receipt, &reply.content)?;
        if reply.content.trim().is_empty() {
            return Err(format!("model returned no text (finish_reason {}, reasoning_tokens {:?}); usage receipt saved; a reasoning model may have spent the whole output limit; no retry", reply.receipt.finish_reason, reply.receipt.reasoning_tokens));
        }
        Ok(reply)
    }
    pub fn call_decisions(
        &mut self,
        directory: &Path,
        model: &str,
        state: Value,
        questions: Value,
    ) -> Result<DecisionReply> {
        if self.dry_run {
            return Err("dry-run cannot dispatch paid requests".into());
        }
        let estimate = self.estimate_decisions(model, &state, &questions)?;
        self.preflight(std::slice::from_ref(&estimate))?;
        let serialized_state =
            serde_json::to_string(&state).map_err(|_| "cannot serialize decisions state")?;
        let serialized_questions = serde_json::to_string(&questions)
            .map_err(|_| "cannot serialize decisions questions")?;
        credential_check(&serialized_state)?;
        credential_check(&serialized_questions)?;
        let body = json!({"model": model, "state": state, "questions": questions});
        let (number, payload) = self.dispatch(
            directory,
            DECISIONS_ENDPOINT,
            &body,
            &estimate,
            "decisions",
            true,
        )?;
        let reply = parse_decisions_reply(&payload, model)?;
        self.record_receipt(directory, number, &estimate, &reply.receipt, &reply.raw)?;
        Ok(reply)
    }
}

pub fn parse_decisions_reply(raw: &str, requested: &str) -> Result<DecisionReply> {
    let value: Value =
        serde_json::from_str(raw).map_err(|_| "OpenRouter Decisions returned malformed JSON")?;
    if !value["error"].is_null() {
        return Err("OpenRouter Decisions returned an error; details suppressed".into());
    }
    let answers = value["answers"]
        .as_object()
        .ok_or("missing decisions answers object")?
        .clone();
    let input_tokens = value.pointer("/usage/input_tokens").and_then(Value::as_u64);
    let output_tokens = value
        .pointer("/usage/output_tokens")
        .and_then(Value::as_u64);
    let total_tokens = match (input_tokens, output_tokens) {
        (Some(i), Some(o)) => i.checked_add(o),
        (Some(i), None) => Some(i),
        _ => None,
    };
    let cost = value
        .pointer("/usage/cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0);
    let upstream_cost_usd = value
        .pointer("/usage/cost_details/upstream_inference_cost")
        .and_then(Value::as_f64)
        .filter(|c| c.is_finite() && *c >= 0.0);
    Ok(DecisionReply {
        raw: raw.to_owned(),
        answers,
        receipt: Receipt {
            requested_model: requested.into(),
            returned_model: value["model"]
                .as_str()
                .ok_or("missing returned model ID")?
                .into(),
            finish_reason: "stop".into(),
            reported_cost_usd: cost,
            total_tokens,
            prompt_tokens: input_tokens,
            completion_tokens: output_tokens,
            reasoning_tokens: None,
            upstream_cost_usd,
        },
    })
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
    let upstream_cost_usd = value
        .pointer("/usage/cost_details/upstream_inference_cost")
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
            upstream_cost_usd,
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
        assert!(model_name("typesafe/jev-1.14"));
        assert!(model_name("~typesafe/jev-latest"));
        assert!(!model_name("~"));
        assert!(!model_name("a/b\nurl=evil"));
        assert!(!model_name("$(exec)"));
    }
    #[test]
    fn decisions_reply_and_fail_closed_answers() {
        let raw = json!({
            "id": "gen-dec-1",
            "model": "typesafe/jev-1.14-20261001",
            "provider": "TypeSafe",
            "answers": {
                "verdict": {"type":"choice","choice":"pass","confidence":0.92,"probabilities":{"pass":0.95,"fail":0.05}},
                "score": {"type":"score","score":8.84,"confidence":0.88},
                "refused": {"type":"refusal"}
            },
            "usage": {"cost": 0.0012, "input_tokens": 28000, "output_tokens": 50}
        })
        .to_string();
        let reply = parse_decisions_reply(&raw, "typesafe/jev-1.14").unwrap();
        assert_eq!(reply.receipt.reported_cost_usd, Some(0.0012));
        assert_eq!(reply.receipt.prompt_tokens, Some(28000));
        assert_eq!(reply.receipt.total_tokens, Some(28050));
        let choice = ChoiceDecision::parse(&reply.answers, "verdict", &["pass", "fail"]).unwrap();
        assert_eq!(choice.choice, "pass");
        assert_eq!(choice.probability, Some(0.95));
        let score = ScoreDecision::parse(&reply.answers, "score", 10).unwrap();
        assert_eq!(score.rounded, 9);
        assert!(ChoiceDecision::parse(&reply.answers, "refused", &["pass", "fail"]).is_err());
        assert!(ScoreDecision::parse(&reply.answers, "refused", 10).is_err());
        assert!(ChoiceDecision::parse(&reply.answers, "missing", &["pass"]).is_err());
    }
}
