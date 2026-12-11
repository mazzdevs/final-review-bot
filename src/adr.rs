use crate::evidence::{safe_path, valid_repo, Evidence, PrSnapshot};
use crate::model::{ChoiceDecision, Receipt, ScoreDecision};
use crate::workflow::{Citation, Verdict};
use crate::{digest, read_bounded, valid_sha, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::Path;

const ARTIFACT: &str = "pull_request";

#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct StandardSource {
    pub repo: String,
    #[serde(rename = "ref")]
    pub git_ref: String,
    pub commit: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Applicability {
    pub target_repos: Vec<String>,
    pub artifact_types: Vec<String>,
    pub file_globs: Vec<String>,
    pub content_signals: Vec<String>,
    pub applies_when: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub not_applicable_when: Vec<String>,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Judging {
    /// Overrides the workflow's pass score for this ADR.
    pub pass_score: Option<u8>,
    /// Sources a passing quotation must come from: `diff`, `pr_description` or `context`.
    pub evidence_sources: Vec<String>,
    /// A non-blocking ADR is rated and reported but cannot fail the run.
    pub blocking: bool,
}
impl Judging {
    fn kinds(&self) -> Vec<&'static str> {
        self.evidence_sources
            .iter()
            .filter_map(|s| match s.as_str() {
                "diff" => Some("diff"),
                "pr_description" => Some("author_claim"),
                "context" => Some("context_source"),
                _ => None,
            })
            .collect()
    }
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Adr {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub category: String,
    pub status: String,
    pub declared_repos: Vec<String>,
    pub source_path: String,
    pub source_sha256: String,
    pub applicability: Applicability,
    pub judging: Judging,
    pub requirements: Vec<String>,
    pub pass_criteria: String,
    pub fail_criteria: String,
}
#[derive(Debug, Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Standard {
    pub schema_version: u8,
    pub id: String,
    pub title: String,
    pub source: StandardSource,
    pub adrs: Vec<Adr>,
    #[serde(skip)]
    pub sha256: String,
}

fn bounded(values: &[String], max_items: usize, max_len: usize, allow_empty: bool) -> bool {
    (allow_empty || !values.is_empty())
        && values.len() <= max_items
        && values
            .iter()
            .all(|v| !v.trim().is_empty() && v.len() <= max_len && !v.chars().any(char::is_control))
}

impl Standard {
    pub fn load(path: &Path) -> Result<Self> {
        let text = read_bounded(path, 256 * 1024)?;
        let mut standard: Self =
            serde_json::from_str(&text).map_err(|_| "invalid ADR standard JSON/schema")?;
        standard.sha256 = digest(text.as_bytes())?;
        standard.validate()?;
        Ok(standard)
    }
    fn validate(&self) -> Result<()> {
        let source = &self.source;
        if self.schema_version != 1
            || self.id.is_empty()
            || self.title.is_empty()
            || !valid_repo(&source.repo)
            || source.git_ref.is_empty()
            || !valid_sha(&source.commit)
            || self.adrs.is_empty()
            || self.adrs.len() > 64
        {
            return Err("invalid ADR standard header, pinned source or ADR count".into());
        }
        let mut seen = HashSet::new();
        for adr in &self.adrs {
            let a = &adr.applicability;
            let one = |s: &String| bounded(std::slice::from_ref(s), 1, 600, false);
            if adr.id.is_empty()
                || adr.id.len() > 16
                || !adr
                    .id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
                || !seen.insert(adr.id.as_str())
                || ![&adr.slug, &adr.title, &adr.category, &adr.status]
                    .into_iter()
                    .all(one)
                || !one(&adr.pass_criteria)
                || !one(&adr.fail_criteria)
                || !safe_path(&adr.source_path)
                || adr.source_sha256.len() != 64
                || !adr.source_sha256.bytes().all(|b| b.is_ascii_hexdigit())
                || !bounded(&adr.declared_repos, 8, 80, false)
                || !bounded(&adr.requirements, 16, 600, false)
                || !bounded(&a.target_repos, 8, 120, false)
                || !bounded(&a.artifact_types, 8, 64, false)
                || !bounded(&a.file_globs, 16, 160, true)
                || !bounded(&a.content_signals, 16, 80, true)
                || !bounded(&a.applies_when, 8, 600, false)
                || !bounded(&a.not_applicable_when, 8, 600, true)
                || adr
                    .judging
                    .pass_score
                    .is_some_and(|n| !(1..=10).contains(&n))
                || adr.judging.evidence_sources.is_empty()
                || adr.judging.kinds().len() != adr.judging.evidence_sources.len()
            {
                return Err("invalid or duplicate ADR entry in standard".into());
            }
        }
        Ok(())
    }
    /// Only the fields Jev needs; provenance stays local.
    pub fn model_view(&self, default_pass_score: u8) -> Vec<Value> {
        self.adrs.iter().map(|a| json!({"id":a.id,"title":a.title,"category":a.category,"applicability":a.applicability,"pass_score":a.judging.pass_score.unwrap_or(default_pass_score),"pass_evidence_sources":a.judging.evidence_sources,"requirements":a.requirements,"pass_criteria":a.pass_criteria,"fail_criteria":a.fail_criteria})).collect()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct Hint {
    pub applicable: bool,
    pub basis: String,
}

/// `*` matches within a path segment, `**` across segments, `**/` also matches no directory.
pub fn glob(pattern: &[u8], text: &[u8]) -> bool {
    match pattern {
        [] => text.is_empty(),
        [b'*', b'*', b'/', rest @ ..] => {
            glob(rest, text)
                || text
                    .iter()
                    .enumerate()
                    .any(|(i, c)| *c == b'/' && glob(rest, &text[i + 1..]))
        }
        [b'*', b'*', rest @ ..] => (0..=text.len()).any(|i| glob(rest, &text[i..])),
        [b'*', rest @ ..] => {
            let end = text.iter().position(|c| *c == b'/').unwrap_or(text.len());
            (0..=end).any(|i| glob(rest, &text[i..]))
        }
        [b'?', rest @ ..] => text.first().is_some_and(|c| *c != b'/') && glob(rest, &text[1..]),
        [c, rest @ ..] => text.first() == Some(c) && glob(rest, &text[1..]),
    }
}

impl Adr {
    /// Advisory pre-classification from structure only; the judge makes the final call.
    pub fn hint(&self, repos: &[&str], paths: &[&str], text_lower: &str) -> Hint {
        let a = &self.applicability;
        let no = |basis: &str| Hint {
            applicable: false,
            basis: basis.into(),
        };
        if !a.artifact_types.iter().any(|t| t == ARTIFACT) {
            return no("artifact type is not a pull request");
        }
        if !a
            .target_repos
            .iter()
            .any(|t| t == "*" || repos.iter().any(|r| r.eq_ignore_ascii_case(t)))
        {
            return no("PR repository is not a target repository");
        }
        let matched_glob = a.file_globs.iter().find_map(|g| {
            paths
                .iter()
                .find(|p| glob(g.as_bytes(), p.as_bytes()))
                .map(|p| format!("{g} ~ {p}"))
        });
        if !a.file_globs.is_empty() && matched_glob.is_none() {
            return no("no changed file matches the ADR file globs");
        }
        let signal = a
            .content_signals
            .iter()
            .find(|s| text_lower.contains(&s.to_lowercase()));
        if !a.content_signals.is_empty() && signal.is_none() {
            return no("no ADR content signal appears in the diff or description");
        }
        let mut basis = String::from("repository, artifact type");
        if let Some(g) = matched_glob {
            basis.push_str(&format!(", file glob {g}"));
        }
        if let Some(s) = signal {
            basis.push_str(&format!(", content signal \"{s}\""));
        }
        Hint {
            applicable: true,
            basis,
        }
    }
}

pub fn hints(standard: &Standard, evidence: &Evidence) -> Vec<Hint> {
    let repos: Vec<_> = evidence
        .prs
        .iter()
        .map(|p| p.reference.repo.as_str())
        .collect();
    let mut paths: Vec<_> = evidence
        .sources
        .iter()
        .filter(|s| ["head_source", "base_source"].contains(&s.kind.as_str()))
        .map(|s| s.path.as_str())
        .collect();
    paths.sort_unstable();
    paths.dedup();
    let text = evidence
        .sources
        .iter()
        .filter(|s| ["diff", "author_claim"].contains(&s.kind.as_str()))
        .map(|s| s.content.as_str())
        .collect::<Vec<_>>()
        .join("\n")
        .to_lowercase();
    standard
        .adrs
        .iter()
        .map(|adr| adr.hint(&repos, &paths, &text))
        .collect()
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Entry {
    id: String,
    status: Verdict,
    rating: Option<u8>,
    applicability: String,
    reason: String,
    evidence: Vec<Citation>,
}
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Reply {
    adrs: Vec<Entry>,
    gaps: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rating {
    pub id: String,
    pub slug: String,
    pub title: String,
    pub category: String,
    pub status: Verdict,
    pub rating: Option<u8>,
    pub applicability: String,
    pub reason: String,
    pub pass_score: u8,
    pub blocking: bool,
    pub hint: Hint,
    pub hint_overridden: bool,
    pub evidence: Vec<Citation>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Summary {
    pub total: usize,
    pub applicable: usize,
    pub not_applicable: usize,
    pub pass: usize,
    pub fail: usize,
    pub blocking_fail: usize,
    pub insufficient: usize,
    pub rated: usize,
    pub mean_rating: Option<f64>,
    pub hint_overrides: usize,
    pub applicable_ids: Vec<String>,
    pub not_applicable_ids: Vec<String>,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Ratings {
    pub schema_version: u8,
    pub standard: Value,
    pub prs: Vec<PrSnapshot>,
    pub judge_model: String,
    pub pass_score: u8,
    pub summary: Summary,
    pub adrs: Vec<Rating>,
    pub gaps: Vec<String>,
    pub receipt: Option<Receipt>,
}

impl Summary {
    fn from_adrs(adrs: &[Rating]) -> Self {
        let count = |v: Verdict| adrs.iter().filter(|r| r.status == v).count();
        let ids = |applicable: bool| {
            adrs.iter()
                .filter(|r| (r.status != Verdict::NotApplicable) == applicable)
                .map(|r| r.id.clone())
                .collect::<Vec<_>>()
        };
        let rated: Vec<f64> = adrs
            .iter()
            .filter_map(|r| r.rating.map(f64::from))
            .collect();
        Self {
            total: adrs.len(),
            not_applicable: count(Verdict::NotApplicable),
            applicable: adrs.len() - count(Verdict::NotApplicable),
            pass: count(Verdict::Pass),
            fail: count(Verdict::Fail),
            blocking_fail: adrs
                .iter()
                .filter(|r| r.status == Verdict::Fail && r.blocking)
                .count(),
            insufficient: count(Verdict::Insufficient),
            rated: rated.len(),
            mean_rating: (!rated.is_empty())
                .then(|| (rated.iter().sum::<f64>() / rated.len() as f64 * 100.0).round() / 100.0),
            hint_overrides: adrs.iter().filter(|r| r.hint_overridden).count(),
            applicable_ids: ids(true),
            not_applicable_ids: ids(false),
        }
    }
}

pub fn score_scale(pass_score: u8) -> Vec<String> {
    vec![
        "0: complete violation or absence of required safeguards".into(),
        "1: severe violations across almost all requirements".into(),
        "2: major required criteria missing or contradicted".into(),
        "3: multiple important requirements unmet".into(),
        "4: partial attempt with key requirements missing".into(),
        "5: half-complete compliance with material gaps".into(),
        "6: most requirements attempted but at least one key check is flawed or incomplete".into(),
        "7: close to passing but falls short of full compliance".into(),
        format!(
            "8: passes cleanly with minor non-blocking rough edges (threshold {pass_score}/10)"
        ),
        "9: strong pass, all applicable requirements clearly met in supplied source".into(),
        "10: exemplary pass, thorough and unambiguous compliance across every requirement".into(),
    ]
}

pub fn decision_questions(standard: &Standard, hints: &[Hint], default_pass_score: u8) -> Value {
    let mut questions = serde_json::Map::new();
    for (adr, hint) in standard.adrs.iter().zip(hints) {
        let pass_score = adr.judging.pass_score.unwrap_or(default_pass_score);
        let mut instructions = format!(
            "ADR {} — {} (category: {}). Applies when: {}.",
            adr.id,
            adr.title,
            adr.category,
            adr.applicability.applies_when.join("; ")
        );
        if !adr.applicability.not_applicable_when.is_empty() {
            instructions.push_str(&format!(
                " Not applicable when: {}.",
                adr.applicability.not_applicable_when.join("; ")
            ));
        }
        instructions.push_str(&format!(
            " Requirements: {}. Local pre-classification hint: likely_applicable={} ({}). Rely strictly on supplied diff/source/context evidence (source inspection only; no executed tests).",
            adr.requirements.join("; "),
            hint.applicable,
            hint.basis
        ));
        let na_desc = if adr.applicability.not_applicable_when.is_empty() {
            "This ADR does not govern the changed repositories, files, or behavior in this PR."
                .into()
        } else {
            format!(
                "This ADR does not apply: {}",
                adr.applicability.not_applicable_when.join("; ")
            )
        };
        questions.insert(
            format!("adr_{}_status", adr.id),
            json!({
                "type": "choice",
                "instructions": instructions,
                "criteria": {
                    "not_applicable": na_desc,
                    "pass": format!("ADR applies and supplied evidence satisfies pass criteria: {}", adr.pass_criteria),
                    "fail": format!("ADR applies and supplied evidence violates requirements or matches fail criteria: {}", adr.fail_criteria),
                    "insufficient": "ADR appears applicable, but required evidence is missing or truncated from supplied sources."
                }
            }),
        );
        questions.insert(
            format!("adr_{}_score", adr.id),
            json!({
                "type": "score",
                "instructions": format!(
                    "Rate how well this PR satisfies ADR {} ({}) on a 0-10 scale (pass threshold {}/10). Pass criteria: {}. Fail criteria: {}.",
                    adr.id, adr.title, pass_score, adr.pass_criteria, adr.fail_criteria
                ),
                "criteria": score_scale(pass_score)
            }),
        );
    }
    Value::Object(questions)
}

impl Ratings {
    /// Parses Decisions API answers (one status choice + one 0-10 score per ADR) fail-closed.
    pub fn from_decisions(
        answers: &serde_json::Map<String, Value>,
        standard: &Standard,
        hints: &[Hint],
        threshold: u8,
        shown: &Evidence,
        judge_model: &str,
    ) -> Result<Self> {
        let mut adrs = Vec::new();
        let mut gaps = Vec::new();
        for (adr, hint) in standard.adrs.iter().zip(hints) {
            let status_key = format!("adr_{}_status", adr.id);
            let score_key = format!("adr_{}_score", adr.id);
            let choice = ChoiceDecision::parse(
                answers,
                &status_key,
                &["pass", "fail", "insufficient", "not_applicable"],
            )?;
            let score = ScoreDecision::parse(answers, &score_key, 10)?;
            let pass_score = adr.judging.pass_score.unwrap_or(threshold);
            let raw_status = match choice.choice.as_str() {
                "pass" => Verdict::Pass,
                "fail" => Verdict::Fail,
                "insufficient" => Verdict::Insufficient,
                _ => Verdict::NotApplicable,
            };
            let (status, rating) = match raw_status {
                Verdict::NotApplicable => (Verdict::NotApplicable, None),
                Verdict::Insufficient => (Verdict::Insufficient, None),
                Verdict::Fail => {
                    let rating = if score.score < f64::from(pass_score) {
                        (score.score.floor() as u8).min(pass_score.saturating_sub(1))
                    } else {
                        gaps.push(format!(
                            "ADR {} ({}) failed status choice despite score {:.2}/10; kept as fail.",
                            adr.id, adr.title, score.score
                        ));
                        score.rounded
                    };
                    (Verdict::Fail, Some(rating))
                }
                Verdict::Pass => {
                    if score.rounded < pass_score {
                        gaps.push(format!(
                            "ADR {} ({}) scored {:.2}/10 (below threshold {}/10) despite pass choice; downgraded to fail.",
                            adr.id, adr.title, score.score, pass_score
                        ));
                        (Verdict::Fail, Some(score.rounded))
                    } else {
                        (Verdict::Pass, Some(score.rounded))
                    }
                }
            };
            let applicability = if status == Verdict::NotApplicable {
                format!(
                    "Not applicable per {judge_model} ({}); hint: {}",
                    choice.format_summary(),
                    hint.basis
                )
            } else {
                format!(
                    "Applicable per {judge_model} ({}); hint: {}",
                    choice.format_summary(),
                    hint.basis
                )
            };
            let score_note = match rating {
                Some(r) => format!(
                    "score {r}/10 (expected {:.2}{})",
                    score.score,
                    score
                        .confidence
                        .map(|c| format!(", conf={c:.2}"))
                        .unwrap_or_default()
                ),
                None => "not scored".into(),
            };
            let reason = format!(
                "Decision ({judge_model}): {}; {score_note}.",
                choice.format_summary()
            );
            adrs.push(Rating {
                id: adr.id.clone(),
                slug: adr.slug.clone(),
                title: adr.title.clone(),
                category: adr.category.clone(),
                pass_score,
                blocking: adr.judging.blocking,
                hint_overridden: hint.applicable == (status == Verdict::NotApplicable),
                hint: hint.clone(),
                status,
                rating,
                applicability,
                reason,
                evidence: Vec::new(),
            });
        }
        let summary = Summary::from_adrs(&adrs);
        Ok(Self {
            schema_version: 1,
            standard: json!({"id":standard.id,"source":standard.source,"file_sha256":standard.sha256}),
            prs: shown.prs.clone(),
            judge_model: judge_model.into(),
            pass_score: threshold,
            summary,
            adrs,
            gaps,
            receipt: None,
        })
    }
    /// Validates the judge reply and returns one record per standard ADR, in standard order.
    pub fn parse(
        raw: &str,
        standard: &Standard,
        hints: &[Hint],
        threshold: u8,
        shown: &Evidence,
        judge_model: &str,
    ) -> Result<Self> {
        let reply: Reply = serde_json::from_str(raw)
            .map_err(|_| "judge did not return the strict ADR ratings schema")?;
        if reply.adrs.len() != standard.adrs.len() || reply.gaps.len() > 20 {
            return Err("judge must return exactly one entry per standard ADR".into());
        }
        let mut entries = std::collections::HashMap::new();
        for entry in reply.adrs {
            let id = entry.id.clone();
            if !standard.adrs.iter().any(|a| a.id == id) || entries.insert(id, entry).is_some() {
                return Err("judge returned an unknown or duplicate ADR ID".into());
            }
        }
        let mut adrs = Vec::new();
        for (adr, hint) in standard.adrs.iter().zip(hints) {
            let entry = entries.remove(&adr.id).ok_or("judge omitted an ADR")?;
            let (reason, applicability) =
                (entry.reason.trim().len(), entry.applicability.trim().len());
            if !(20..=1200).contains(&reason)
                || !(10..=400).contains(&applicability)
                || entry.evidence.len() > 4
            {
                return Err(
                    "ADR rating needs a bounded applicability, reason and at most 4 quotes".into(),
                );
            }
            for citation in &entry.evidence {
                let source = shown
                    .sources
                    .iter()
                    .find(|s| s.id == citation.source)
                    .ok_or("judge cited an unknown source")?;
                if !(12..=3000).contains(&citation.quote.len())
                    || !source.content.contains(&citation.quote)
                {
                    return Err("judge citation is not an exact source excerpt".into());
                }
            }
            let pass_score = adr.judging.pass_score.unwrap_or(threshold);
            let allowed = adr.judging.kinds();
            let grounded = entry.evidence.iter().any(|c| {
                shown
                    .sources
                    .iter()
                    .any(|s| s.id == c.source && allowed.contains(&s.kind.as_str()))
            });
            let valid = match entry.status {
                Verdict::Pass => {
                    entry.rating.is_some_and(|r| (pass_score..=10).contains(&r)) && grounded
                }
                Verdict::Fail => entry.rating.is_some_and(|r| r < pass_score),
                Verdict::Insufficient | Verdict::NotApplicable => entry.rating.is_none(),
            };
            if !valid {
                return Err(format!(
                    "ADR {} has an inconsistent status, rating or pass evidence outside its allowed sources",
                    adr.id
                ));
            }
            adrs.push(Rating {
                id: adr.id.clone(),
                slug: adr.slug.clone(),
                title: adr.title.clone(),
                category: adr.category.clone(),
                pass_score,
                blocking: adr.judging.blocking,
                hint_overridden: hint.applicable == (entry.status == Verdict::NotApplicable),
                hint: hint.clone(),
                status: entry.status,
                rating: entry.rating,
                applicability: entry.applicability,
                reason: entry.reason,
                evidence: entry.evidence,
            });
        }
        let summary = Summary::from_adrs(&adrs);
        Ok(Self {
            schema_version: 1,
            standard: json!({"id":standard.id,"source":standard.source,"file_sha256":standard.sha256}),
            prs: shown.prs.clone(),
            judge_model: judge_model.into(),
            pass_score: threshold,
            summary,
            adrs,
            gaps: reply.gaps,
            receipt: None,
        })
    }
    pub fn outcome(&self) -> &'static str {
        let s = &self.summary;
        if s.blocking_fail > 0 {
            "fail"
        } else if s.insufficient > 0 {
            "insufficient"
        } else if s.pass + s.fail > 0 {
            "pass"
        } else {
            "not_applicable"
        }
    }
}

pub fn schema() -> Value {
    json!({"type":"object","additionalProperties":false,"required":["adrs","gaps"],"properties":{
        "gaps":{"type":"array","items":{"type":"string"}},
        "adrs":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["id","status","rating","applicability","reason","evidence"],"properties":{
            "id":{"type":"string"},
            "status":{"type":"string","enum":["pass","fail","insufficient","not_applicable"]},
            "rating":{"anyOf":[{"type":"integer","minimum":0,"maximum":10},{"type":"null"}]},
            "applicability":{"type":"string"},"reason":{"type":"string"},
            "evidence":{"type":"array","items":{"type":"object","additionalProperties":false,"required":["source","quote"],"properties":{"source":{"type":"string"},"quote":{"type":"string"}}}}
        }}}
    }})
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::evidence::Source;

    fn standard() -> Standard {
        let adr = |id: &str, artifacts: &[&str], globs: &[&str], signals: &[&str]| {
            json!({"id":id,"slug":format!("slug-{id}"),"title":format!("Synthetic ADR {id}"),"category":"synthetic","status":"accepted","declared_repos":["all"],"source_path":format!("policies/{id}.md"),"source_sha256":"a".repeat(64),
            "applicability":{"target_repos":["*"],"artifact_types":artifacts,"file_globs":globs,"content_signals":signals,"applies_when":["synthetic"],"not_applicable_when":["synthetic"]},
            "judging":{"pass_score":null,"evidence_sources":["diff"],"blocking":true},
            "requirements":["Synthetic requirement."],"pass_criteria":"met","fail_criteria":"unmet"})
        };
        serde_json::from_value(json!({"schema_version":1,"id":"synthetic","title":"Synthetic","source":{"repo":"o/policies","ref":"main","commit":"b".repeat(40)},
            "adrs":[adr("1",&["pull_request"],&["**"],&[]),adr("2",&["pull_request"],&["**/*.md"],&[]),adr("3",&["ticket"],&["**"],&[])]})).unwrap()
    }
    fn source_id() -> String {
        format!("diff:o/r@{}:PR.diff", "c".repeat(40))
    }
    fn shown() -> Evidence {
        Evidence {
            prs: vec![],
            limitations: vec![],
            sources: vec![Source::new(
                "diff",
                "o/r",
                &"c".repeat(40),
                "PR.diff",
                "+export const enabled = true;\n".into(),
            )
            .unwrap()],
        }
    }
    fn entry(id: &str, status: &str, rating: Value, quote: &str) -> Value {
        let evidence = if quote.is_empty() {
            json!([])
        } else {
            json!([{"source":source_id(),"quote":quote}])
        };
        json!({"id":id,"status":status,"rating":rating,"applicability":"Short applicability.","reason":"A sufficiently detailed reason.","evidence":evidence})
    }
    fn parse(entries: Value) -> Result<Ratings> {
        let s = standard();
        let h: Vec<_> = s
            .adrs
            .iter()
            .map(|a| a.hint(&["o/r"], &["src/a.ts"], ""))
            .collect();
        let raw = json!({"adrs":entries,"gaps":[]}).to_string();
        Ratings::parse(&raw, &s, &h, 8, &shown(), "typesafe/jev-router")
    }

    #[test]
    fn globs_match_segments_and_recursion() {
        let m = |p: &str, t: &str| glob(p.as_bytes(), t.as_bytes());
        assert!(m("**", "a/b/c.ts") && m("**/*.md", "README.md") && m("**/*.md", "a/b/c.md"));
        assert!(m("**/rpt_*.sql", "models/x/rpt_a.sql") && m("src/*.ts", "src/a.ts"));
        assert!(!m("src/*.ts", "src/a/b.ts") && !m("**/*.md", "a.mdx") && !m("a?c", "a/c"));
    }
    #[test]
    fn hints_use_artifact_glob_and_signal() {
        let s = standard();
        let hint = |i: usize, paths: &[&str], text: &str| s.adrs[i].hint(&["o/r"], paths, text);
        assert!(hint(0, &["a.ts"], "").applicable);
        assert!(!hint(1, &["a.ts"], "").applicable && hint(1, &["docs/a.md"], "").applicable);
        assert_eq!(
            hint(2, &["a.ts"], "").basis,
            "artifact type is not a pull request"
        );
        let mut signal = s.adrs[0].clone();
        signal.applicability.content_signals = vec!["Mutex".into()];
        assert!(!signal.hint(&["o/r"], &["a.ts"], "plain").applicable);
        assert!(signal.hint(&["o/r"], &["a.ts"], "uses a mutex").applicable);
        signal.applicability.target_repos = vec!["other/repo".into()];
        assert!(!signal.hint(&["o/r"], &["a.ts"], "mutex").applicable);
    }
    #[test]
    fn not_applicable_when_is_optional_and_omitted_when_empty() {
        let raw = json!({
            "schema_version": 1,
            "id": "synthetic",
            "title": "Synthetic",
            "source": {"repo": "o/policies", "ref": "main", "commit": "b".repeat(40)},
            "adrs": [{
                "id": "1", "slug": "slug-1", "title": "Synthetic ADR 1",
                "category": "synthetic", "status": "accepted", "declared_repos": ["all"],
                "source_path": "policies/1.md", "source_sha256": "a".repeat(64),
                "applicability": {
                    "target_repos": ["*"], "artifact_types": ["pull_request"],
                    "file_globs": ["**"], "content_signals": [],
                    "applies_when": ["PR changes feature-flag behavior."]
                },
                "judging": {"pass_score": null, "evidence_sources": ["diff"], "blocking": true},
                "requirements": ["Synthetic requirement."],
                "pass_criteria": "met", "fail_criteria": "unmet"
            }]
        });
        let std: Standard = serde_json::from_value(raw).unwrap();
        std.validate().unwrap();
        assert!(std.adrs[0].applicability.not_applicable_when.is_empty());
        let view = std.model_view(8);
        assert!(view[0]["applicability"]
            .get("not_applicable_when")
            .is_none());
    }
    #[test]
    fn standard_rejects_bad_schema_duplicates_and_unknown_fields() {
        let good = serde_json::to_value(standard()).unwrap();
        let load = |value: Value| serde_json::from_value::<Standard>(value).map(|s| s.validate());
        assert!(load(good.clone()).unwrap().is_ok());
        let mut dup = good.clone();
        dup["adrs"][1]["id"] = json!("1");
        let mut unknown = good.clone();
        unknown["shell"] = json!("evil");
        let mut unpinned = good;
        unpinned["source"]["commit"] = json!("main");
        assert!(load(dup).unwrap().is_err());
        assert!(load(unknown).is_err());
        assert!(load(unpinned).unwrap().is_err());
    }
    #[test]
    fn not_applicable_is_unscored_and_excluded_from_the_mean() {
        let ratings = parse(json!([
            entry("1", "pass", json!(9), "export const enabled = true;"),
            entry("2", "fail", json!(3), ""),
            entry("3", "not_applicable", json!(null), "")
        ]))
        .unwrap();
        let s = &ratings.summary;
        assert_eq!(
            (s.total, s.applicable, s.not_applicable, s.rated),
            (3, 2, 1, 2)
        );
        assert_eq!(s.mean_rating, Some(6.0));
        assert_eq!(s.not_applicable_ids, ["3"]);
        assert_eq!(ratings.outcome(), "fail");
        assert!(ratings.adrs[2].rating.is_none());
        assert!(!ratings.adrs[0].hint_overridden && ratings.adrs[1].hint_overridden);
        assert!(!ratings.adrs[2].hint_overridden);
    }
    #[test]
    fn per_adr_judging_controls_threshold_sources_and_blocking() {
        let mut s = standard();
        let h: Vec<_> = s
            .adrs
            .iter()
            .map(|a| a.hint(&["o/r"], &["a.md"], ""))
            .collect();
        let run = |s: &Standard, rating: u8, status: &str| {
            let na = |id: &str| entry(id, "not_applicable", json!(null), "");
            let first = entry("1", status, json!(rating), "export const enabled = true;");
            let raw = json!({"adrs":[first, na("2"), na("3")],"gaps":[]}).to_string();
            Ratings::parse(&raw, s, &h, 8, &shown(), "j")
        };
        assert!(run(&s, 7, "pass").is_err());
        s.adrs[0].judging.pass_score = Some(6);
        assert_eq!(run(&s, 7, "pass").unwrap().adrs[0].pass_score, 6);
        assert!(run(&s, 6, "fail").is_err());
        s.adrs[0].judging.evidence_sources = vec!["pr_description".into()];
        assert!(run(&s, 9, "pass").is_err());
        s.adrs[0].judging.evidence_sources = vec!["diff".into()];
        s.adrs[0].judging.blocking = false;
        let advisory = run(&s, 3, "fail").unwrap();
        assert_eq!(
            (advisory.summary.fail, advisory.summary.blocking_fail),
            (1, 0)
        );
        assert_eq!(advisory.outcome(), "pass");
        s.adrs[0].judging.evidence_sources = vec!["other".into()];
        assert!(s.validate().is_err());
    }
    #[test]
    fn inconsistent_or_ungrounded_ratings_are_rejected() {
        let ok = |id: &str| entry(id, "not_applicable", json!(null), "");
        for bad in [
            entry("1", "not_applicable", json!(5), ""),
            entry("1", "pass", json!(9), ""),
            entry("1", "pass", json!(7), "export const enabled = true;"),
            entry("1", "fail", json!(9), ""),
            entry("1", "insufficient", json!(4), ""),
            entry("1", "pass", json!(9), "an invented quotation absent here"),
        ] {
            assert!(parse(json!([bad, ok("2"), ok("3")])).is_err());
        }
        assert!(parse(json!([ok("1"), ok("2")])).is_err());
        assert!(parse(json!([ok("1"), ok("1"), ok("3")])).is_err());
        assert!(parse(json!([ok("1"), ok("2"), ok("9")])).is_err());
        assert!(parse(json!([ok("1"), ok("2"), ok("3")])).is_ok());
    }
    #[test]
    fn decisions_ratings_enforce_fail_closed_consistency() {
        let s = standard();
        let h: Vec<_> = s
            .adrs
            .iter()
            .map(|a| a.hint(&["o/r"], &["src/a.ts"], ""))
            .collect();
        let questions = decision_questions(&s, &h, 8);
        assert_eq!(questions.as_object().unwrap().len(), 6);
        let answers = json!({
            "adr_1_status": {"type":"choice","choice":"pass","confidence":0.95,"probabilities":{"pass":0.96,"fail":0.02,"insufficient":0.01,"not_applicable":0.01}},
            "adr_1_score": {"type":"score","score":8.8,"confidence":0.9},
            "adr_2_status": {"type":"choice","choice":"pass","confidence":0.6,"probabilities":{"pass":0.7,"fail":0.3,"insufficient":0.0,"not_applicable":0.0}},
            "adr_2_score": {"type":"score","score":6.2,"confidence":0.8},
            "adr_3_status": {"type":"choice","choice":"not_applicable","confidence":0.99,"probabilities":{"pass":0.0,"fail":0.0,"insufficient":0.01,"not_applicable":0.99}},
            "adr_3_score": {"type":"score","score":0.0,"confidence":0.9}
        });
        let ratings = Ratings::from_decisions(
            answers.as_object().unwrap(),
            &s,
            &h,
            8,
            &shown(),
            "typesafe/jev-1.14",
        )
        .unwrap();
        assert_eq!(ratings.adrs[0].status, Verdict::Pass);
        assert_eq!(ratings.adrs[0].rating, Some(9));
        assert_eq!(ratings.adrs[1].status, Verdict::Fail);
        assert_eq!(ratings.adrs[1].rating, Some(6));
        assert_eq!(ratings.adrs[2].status, Verdict::NotApplicable);
        assert_eq!(ratings.adrs[2].rating, None);
        assert_eq!(ratings.outcome(), "fail");
        assert_eq!(ratings.gaps.len(), 1);
        let mut refused = answers;
        refused["adr_1_status"] = json!({"type":"refusal"});
        assert!(Ratings::from_decisions(
            refused.as_object().unwrap(),
            &s,
            &h,
            8,
            &shown(),
            "typesafe/jev-1.14",
        )
        .is_err());
    }
}
