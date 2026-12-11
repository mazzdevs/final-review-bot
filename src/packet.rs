use crate::evidence::{Evidence, Source};
use crate::{digest, Result};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Coverage {
    pub source: String,
    pub full_sha256: String,
    pub total_lines: usize,
    pub shown: Vec<Window>,
    pub omitted_lines: usize,
    pub selection: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Window {
    pub excerpt: String,
    pub first_line: usize,
    pub last_line: usize,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChangedTest {
    pub path: String,
    pub title: String,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Packet {
    pub evidence: Evidence,
    pub coverage: Vec<Coverage>,
    pub changed_tests: Vec<ChangedTest>,
}

fn test_file(path: &str) -> bool {
    [".test.", ".spec.", "/e2e/", "/tests/"]
        .iter()
        .any(|s| path.contains(s))
}
fn policy_source(source: &Source) -> bool {
    let path = source.path.to_lowercase();
    path.contains("/e2e/")
        || path.starts_with("e2e/")
        || path.contains("playwright")
        || (!test_file(&path) && !path.ends_with(".json") && path.contains("flag"))
        || [
            "useLDFlag",
            "launchDarkly",
            "launchdarkly",
            "useFeatureFlag",
            "ldFlags",
            "initialValues",
            "setValues",
            "isFormChanged",
            "dirty",
        ]
        .iter()
        .any(|s| source.content.contains(s))
}
fn block_for<'a>(source: &Source, evidence: &'a Evidence) -> Option<&'a str> {
    evidence
        .sources
        .iter()
        .filter(|s| s.kind == "diff" && s.repo == source.repo)
        .flat_map(|s| s.content.split("diff --git ").skip(1))
        .find(|block| {
            block.lines().any(|line| {
                line == format!("+++ b/{}", source.path)
                    || line == format!("--- a/{}", source.path)
                    || line == format!("rename to {}", source.path)
                    || line == format!("rename from {}", source.path)
            })
        })
}
fn ranges(source: &Source, evidence: &Evidence) -> Result<Vec<(usize, usize)>> {
    let total = source.content.lines().count();
    if total == 0 {
        return Ok(Vec::new());
    }
    if source.kind == "context_source" || total <= 160 {
        return Ok(vec![(1, total)]);
    }
    let mut result = Vec::new();
    if test_file(&source.path) {
        result.push((1, total.min(60)));
    }
    if let Some(block) = block_for(source, evidence) {
        for line in block.lines().filter(|s| s.starts_with("@@ ")) {
            let part = line
                .split_whitespace()
                .nth(if source.kind == "base_source" { 1 } else { 2 })
                .ok_or("invalid diff hunk")?;
            let mut numbers = part.get(1..).ok_or("invalid diff hunk")?.split(',');
            let first: usize = numbers
                .next()
                .ok_or("invalid diff hunk")?
                .parse()
                .map_err(|_| "invalid diff hunk")?;
            let count: usize = numbers
                .next()
                .unwrap_or("1")
                .parse()
                .map_err(|_| "invalid diff hunk")?;
            let margin = if test_file(&source.path) { 12 } else { 8 };
            let low = first.saturating_sub(margin).max(1);
            let high = first
                .saturating_add(count)
                .saturating_add(margin)
                .min(total);
            if low <= high {
                result.push((low, high));
            }
        }
    }
    result.sort_unstable();
    let mut merged: Vec<(usize, usize)> = Vec::new();
    for (first, last) in result {
        if let Some(previous) = merged.last_mut().filter(|p| first <= p.1.saturating_add(1)) {
            previous.1 = previous.1.max(last);
        } else {
            merged.push((first, last));
        }
    }
    Ok(merged)
}
fn changed_tests(evidence: &Evidence) -> Vec<ChangedTest> {
    let mut tests = Vec::new();
    for source in evidence.sources.iter().filter(|s| s.kind == "diff") {
        let mut path = "";
        for line in source.content.lines() {
            if let Some(value) = line.strip_prefix("+++ b/") {
                path = value;
                continue;
            }
            let Some(added) = line.strip_prefix('+').filter(|_| !line.starts_with("+++")) else {
                continue;
            };
            for pattern in [
                "it(",
                "test(",
                "it.only(",
                "test.only(",
                "it.skip(",
                "test.skip(",
            ] {
                let Some(offset) = added.find(pattern) else {
                    continue;
                };
                if offset > 0
                    && added[..offset]
                        .chars()
                        .next_back()
                        .is_some_and(|c| c.is_alphanumeric() || c == '_' || c == '$')
                {
                    continue;
                }
                let tail = added[offset + pattern.len()..].trim_start();
                let Some(quote) = tail.chars().next().filter(|c| ['\'', '"', '`'].contains(c))
                else {
                    continue;
                };
                if let Some(end) = tail[1..].find(quote) {
                    let title = &tail[1..end + 1];
                    if !title.is_empty()
                        && !title.contains("${")
                        && !title.contains('\\')
                        && !tests
                            .iter()
                            .any(|t: &ChangedTest| t.path == path && t.title == title)
                    {
                        tests.push(ChangedTest {
                            path: path.into(),
                            title: title.into(),
                        });
                    }
                }
            }
        }
    }
    tests
}
impl Packet {
    pub fn build(full: &Evidence, judge: bool) -> Result<Self> {
        Self::assemble(full, judge, false)
    }
    /// Judge packet for ADR review: complete diff, PR description and explicit context.
    pub fn build_adr(full: &Evidence) -> Result<Self> {
        Self::assemble(full, true, true)
    }
    fn assemble(full: &Evidence, judge: bool, adr: bool) -> Result<Self> {
        let mut packet = Self {
            evidence: Evidence {
                prs: full.prs.clone(),
                sources: Vec::new(),
                limitations: full.limitations.clone(),
            },
            coverage: Vec::new(),
            changed_tests: changed_tests(full),
        };
        packet.evidence.limitations.push("Sources are explicitly selected, contiguous pinned excerpts. Model coverage lists head/context omissions; the complete base/diff/author inventory stays private. Base source and author claims are not sent; only explanation receives the complete diff. No missing-test/dependency claim is justified by omission. Test-title inventory covers simple added JS/TS titles, not dynamic, parameterized or other-language cases.".into());
        if adr {
            packet.evidence.limitations.push("ADR judge evidence: the complete diff, the mutable author-written PR description, and explicit context. Changed-file bodies are represented by the diff. Unchanged files, base versions, Jira tickets, CI and live systems are not provided; absence from this packet is not proof of absence.".into());
        } else if judge {
            packet.evidence.limitations.push("Judge evidence is policy-focused: explicit context and changed tests/flag/shared-form-state excerpts; other files remain inventoried but hidden. Use insufficient when omitted context is necessary.".into());
        }
        for source in &full.sources {
            let total = source.content.lines().count();
            let (selected, reason) = match source.kind.as_str() {
                "diff" if !judge => (
                    vec![(1, total)],
                    "complete diff; every changed line retained",
                ),
                "context_source" => (ranges(source, full)?, "explicit context, complete"),
                "head_source" if full.sources.iter().any(|s|s.kind=="context_source" && s.repo==source.repo && s.revision==source.revision && s.path==source.path) => (Vec::new(),"same pinned file supplied completely as explicit context"),
                "diff" | "author_claim" if adr => (vec![(1, total)], "complete diff or PR description"),
                "head_source" if adr => (
                    Vec::new(),
                    "omitted: every changed line is in the complete diff; explicit context is sent separately",
                ),
                "head_source" if !judge && test_file(&source.path) && total > 0 => (
                    vec![(1,total.min(60))],
                    "test setup header; all changed test bodies are retained in the complete diff",
                ),
                "head_source" if judge && policy_source(source) => (
                    ranges(source, full)?,
                    "policy-relevant changed hunks with local context and test setup header",
                ),
                _ => (
                    Vec::new(),
                    "omitted: author claims, content already represented in complete diff, or outside judge policy focus",
                ),
            };
            let lines: Vec<_> = source.content.split_inclusive('\n').collect();
            let mut shown = Vec::new();
            for (first, last) in selected {
                if first == 0 || last == 0 {
                    continue;
                }
                let content = lines
                    .get(first - 1..last)
                    .ok_or("source window outside pinned file")?
                    .concat();
                let mut excerpt = source.clone();
                excerpt.id = format!("S{}", packet.evidence.sources.len() + 1);
                excerpt.sha256 = digest(content.as_bytes())?;
                excerpt.content = content;
                shown.push(Window {
                    excerpt: excerpt.id.clone(),
                    first_line: first,
                    last_line: last,
                });
                packet.evidence.sources.push(excerpt);
            }
            let visible: usize = shown.iter().map(|s| s.last_line - s.first_line + 1).sum();
            packet.coverage.push(Coverage {
                source: source.id.clone(),
                full_sha256: source.sha256.clone(),
                total_lines: total,
                shown,
                omitted_lines: total.saturating_sub(visible),
                selection: reason.into(),
            });
        }
        Ok(packet)
    }
    pub fn model_coverage(&self) -> Vec<&Coverage> {
        self.coverage
            .iter()
            .filter(|c| {
                c.source.starts_with("head_source:") || c.source.starts_with("context_source:")
            })
            .collect()
    }
    pub fn check_size(&self, judge: bool) -> Result<()> {
        self.check_limit(if judge { 64_000 } else { 120_000 }, judge)
    }
    pub fn check_limit(&self, limit: usize, judge: bool) -> Result<()> {
        let view = serde_json::json!({"evidence":self.evidence,"coverage":self.model_coverage(),"changed_tests":self.changed_tests});
        let size = serde_json::to_vec(&view)
            .map_err(|_| "cannot measure packet")?
            .len();
        if size > limit {
            return Err(format!("{} evidence packet is {size} bytes, above {limit}; split the PR set or choose smaller explicit context; no paid request sent",if judge { "judge" } else { "explanation" }));
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn source(kind: &str, path: &str, text: String) -> Source {
        Source::new(kind, "org/repo", &"a".repeat(40), path, text).unwrap()
    }
    #[test]
    fn large_unchanged_documents_are_not_sent_twice() {
        let text = (1..=10000)
            .map(|i| format!("ordinary unchanged documentation row {i}\n"))
            .collect::<String>();
        let diff="diff --git a/docs/contracts.md b/docs/contracts.md\n--- a/docs/contracts.md\n+++ b/docs/contracts.md\n@@ -5000 +5000 @@\n-old contract\n+new contract\n".into();
        let full = Evidence {
            prs: vec![],
            limitations: vec![],
            sources: vec![
                source("diff", "PR.diff", diff),
                source("base_source", "docs/contracts.md", text.clone()),
                source("head_source", "docs/contracts.md", text),
            ],
        };
        let packet = Packet::build(&full, false).unwrap();
        assert!(serde_json::to_vec(&packet).unwrap().len() < 6000);
        assert!(packet
            .evidence
            .sources
            .iter()
            .any(|s| s.content.contains("+new contract")));
        assert!(packet.coverage.iter().any(|c| c.omitted_lines > 9000));
        let judge = Packet::build(&full, true).unwrap();
        assert!(judge.evidence.sources.is_empty());
    }
    #[test]
    fn adr_packet_has_diff_and_description_but_not_changed_file_bodies() {
        let full = Evidence {
            prs: vec![],
            limitations: vec![],
            sources: vec![
                source(
                    "diff",
                    "PR.diff",
                    "diff --git a/a.ts b/a.ts\n+++ b/a.ts\n@@ -1 +1 @@\n+new\n".into(),
                ),
                source(
                    "author_claim",
                    "PR-description.md",
                    "## Problem\nSynthetic.".into(),
                ),
                source("head_source", "a.ts", "const a = 1;\n".into()),
                source("context_source", "ctx.ts", "const ctx = 1;\n".into()),
            ],
        };
        let kinds: Vec<_> = Packet::build_adr(&full)
            .unwrap()
            .evidence
            .sources
            .iter()
            .map(|s| s.kind.clone())
            .collect();
        assert_eq!(kinds, ["diff", "author_claim", "context_source"]);
        let plain: Vec<_> = Packet::build(&full, true)
            .unwrap()
            .evidence
            .sources
            .iter()
            .map(|s| s.kind.clone())
            .collect();
        assert!(!plain.contains(&"author_claim".to_string()));
    }
    #[test]
    fn changed_test_titles_and_real_contiguous_ranges() {
        let diff="diff --git a/e2e/a.spec.ts b/e2e/a.spec.ts\n--- a/e2e/a.spec.ts\n+++ b/e2e/a.spec.ts\n@@ -300 +300 @@\n-old();\n+test('explicit flag ON', () => check());\n";
        let text = (1..=600)
            .map(|i| format!("source line {i} with real content\n"))
            .collect();
        let e = Evidence {
            prs: vec![],
            limitations: vec![],
            sources: vec![
                source("diff", "PR.diff", diff.into()),
                source("head_source", "e2e/a.spec.ts", text),
            ],
        };
        let p = Packet::build(&e, true).unwrap();
        assert_eq!(p.changed_tests[0].title, "explicit flag ON");
        let windows = &p.coverage[1].shown;
        assert_eq!(windows.len(), 2);
        assert!(windows[0].last_line < windows[1].first_line);
        assert!(p
            .evidence
            .sources
            .iter()
            .all(|s| !s.content.contains("source line 150 ")));
        let raw=serde_json::json!({"verdict":"pass","score":9,"reasoning":"A sufficiently detailed independent reason.","findings":[{"criterion":"flag","status":"met","explanation":"The cited source supposedly establishes this criterion.","summary_quotes":["The summary claims explicit flag coverage."],"evidence":[{"source":p.evidence.sources[0].id,"quote":"source line 150 with real content"}]}],"gaps":[]}).to_string();
        assert!(crate::workflow::Grade::parse(
            &raw,
            &["flag".into()],
            8,
            &p.evidence,
            "The summary claims explicit flag coverage."
        )
        .is_err());
    }
}
