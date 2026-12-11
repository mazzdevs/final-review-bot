use crate::{
    digest,
    evidence::{self, Evidence},
    packet::Packet,
    read_bounded, save,
    workflow::{Api, RunReport},
    Result,
};
use serde_json::Value;
use std::fmt::Write;
use std::path::{Path, PathBuf};

fn text(value: &str) -> String {
    value
        .chars()
        .map(|c| match c {
            '&' => "&amp;".into(),
            '<' => "&lt;".into(),
            '>' => "&gt;".into(),
            '\\' | '`' | '[' | ']' | '!' | '*' | '_' | '#' | '|' => format!("\\{c}"),
            c if c.is_control() && c != '\n' && c != '\t' => "�".into(),
            c => c.to_string(),
        })
        .collect()
}
fn quoted(value: &str) -> String {
    let longest = value.split(|c| c != '`').map(str::len).max().unwrap_or(0);
    let fence = "`".repeat((longest + 1).max(3));
    format!("{fence}\n{value}\n{fence}\n")
}
fn url(repo: &str, revision: &str, path: &str, first: usize, last: usize) -> Option<String> {
    if !evidence::valid_repo(repo) || !crate::valid_sha(revision) || !evidence::safe_path(path) {
        return None;
    }
    let encoded = path
        .bytes()
        .map(|b| {
            if b.is_ascii_alphanumeric() || b"-._~/".contains(&b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect::<String>();
    Some(format!(
        "https://github.com/{repo}/blob/{revision}/{encoded}#L{first}-L{last}"
    ))
}
pub fn write(
    directory: &Path,
    report: &RunReport,
    packet: Option<&Packet>,
    historical: bool,
) -> Result<PathBuf> {
    let mut out=String::from("# Private review evidence\n\n**Source inspection only: no browser tests, test execution or live flag evaluation occurred. Do not publish this private source/report.**\n\n");
    writeln!(
        out,
        "- Outcome: **{}**\n- Workflow: {}\n- Explanation model: {}\n- Mode: {}\n",
        text(&report.outcome),
        text(&report.workflow),
        text(&report.summary_model),
        if historical {
            "historical/legacy; not a new judge run"
        } else {
            "current run"
        }
    )
    .unwrap();
    if historical {
        out.push_str("This renders saved artifacts only. No new model call or retrospective validation of the current architecture was performed.\n\n");
    }
    if let Some(error) = &report.error {
        writeln!(out, "## Incomplete run\n\n{}\n", text(error)).unwrap();
    }
    if let Some(estimated) = report.estimated_cost_usd {
        writeln!(
            out,
            "Estimated plan: **${estimated:.6}**; not a guaranteed bill.\n"
        )
        .unwrap();
    }
    if let Some(packet) = packet {
        out.push_str("## Pinned inputs\n\n");
        for pr in &packet.evidence.prs {
            writeln!(
                out,
                "- {}#{} — head `{}`, merge base `{}`",
                text(&pr.reference.repo),
                pr.reference.number,
                text(&pr.head),
                text(&pr.base)
            )
            .unwrap();
        }
        out.push('\n');
    }
    let summary = report
        .tasks
        .iter()
        .find(|t| {
            t.grade.is_none()
                && t.outcome == "complete"
                && t.id
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        })
        .map(|t| directory.join(format!("{}.md", t.id)))
        .filter(|p| p.is_file())
        .map(|p| read_bounded(&p, crate::MAX_BYTES))
        .transpose()?;
    let mut judged = false;
    for task in &report.tasks {
        if let Some(ratings) = &task.ratings {
            judged = true;
            let s = &ratings.summary;
            writeln!(out, "## ADR ratings: {}\n\n{} of {} ADRs applicable, {} not applicable; pass {}, fail {}, insufficient {}; mean rating over {} rated ADRs: **{}**. Full per-ADR report: [adr-ratings.json](adr-ratings.json).\n\n| ADR | Status | Rating | Applicability | Reason |\n|---|---|---|---|---|",
                text(&task.id), s.applicable, s.total, s.not_applicable, s.pass, s.fail, s.insufficient, s.rated,
                s.mean_rating.map(|m| m.to_string()).unwrap_or_else(|| "none".into())).unwrap();
            for r in &ratings.adrs {
                writeln!(
                    out,
                    "| {} | {:?} | {} | {} | {} |",
                    text(&r.id),
                    r.status,
                    r.rating
                        .map(|n| n.to_string())
                        .unwrap_or_else(|| "n/a".into()),
                    text(&r.applicability).replace('\n', " "),
                    text(&r.reason).replace('\n', " ")
                )
                .unwrap();
            }
            out.push('\n');
            for r in ratings.adrs.iter().filter(|r| !r.evidence.is_empty()) {
                writeln!(out, "### ADR {} evidence\n", text(&r.id)).unwrap();
                for c in &r.evidence {
                    writeln!(out, "Source `{}`\n", text(&c.source)).unwrap();
                    out.push_str(&quoted(&c.quote));
                    out.push('\n');
                }
            }
            continue;
        }
        let Some(grade) = &task.grade else {
            continue;
        };
        judged = true;
        writeln!(
            out,
            "## Judge: {}\n\nVerdict: **{:?}**, score: **{}**\n\n{}\n",
            text(&task.id),
            grade.verdict,
            grade
                .score
                .map(|n| n.to_string())
                .unwrap_or_else(|| "not scored".into()),
            text(&grade.reasoning)
        )
        .unwrap();
        if task
            .id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            let path = directory.join(format!("{}-rubric-provenance.json", task.id));
            if path.is_file() {
                let provenance: Value = serde_json::from_str(&read_bounded(&path, 64 * 1024)?)
                    .map_err(|_| "invalid saved rubric provenance")?;
                let source = &provenance["source"];
                if let (Some(repo), Some(revision), Some(path)) = (
                    source["repo"].as_str(),
                    source["revision"].as_str(),
                    source["path"].as_str(),
                ) {
                    if let Some(link) = url(repo, revision, path, 1, 1) {
                        writeln!(
                            out,
                            "Pinned rubric: [{}@{}]({link})\n",
                            text(path),
                            text(revision)
                        )
                        .unwrap();
                    }
                }
                if let Some(hash) = provenance["normative_sha256"].as_str() {
                    writeln!(out, "Normative rubric SHA-256: `{}`.\n", text(hash)).unwrap();
                }
            }
        }
        let decisions_mode = task.api == Some(Api::Decisions);
        for finding in &grade.findings {
            writeln!(
                out,
                "### {} — {:?}\n\n{}\n",
                text(&finding.criterion),
                finding.status,
                text(&finding.explanation)
            )
            .unwrap();
            if decisions_mode && finding.summary_quotes.is_empty() && finding.evidence.is_empty() {
                continue;
            }
            out.push_str("**Explanation claims assessed**\n\n");
            if finding.summary_quotes.is_empty() {
                out.push_str(if historical{"No exact summary linkage was recorded by this legacy response; do not infer one.\n\n"}else{"No summary quotation supplied: the finding must not be interpreted as a checked quote-to-claim link.\n\n"});
            }
            for quote in &finding.summary_quotes {
                if summary.as_ref().is_some_and(|s| !s.contains(quote)) {
                    return Err(
                        "saved summary quotation does not match explanation artifact".into(),
                    );
                }
                if summary.is_none() {
                    out.push_str("Explanation artifact unavailable; this summary link cannot be rechecked locally.\n\n");
                }
                out.push_str(&quoted(quote));
                out.push('\n');
            }
            out.push_str("**Pinned source evidence**\n\n");
            if finding.evidence.is_empty() {
                out.push_str("No source quotation supplied. Missing evidence is not proof of repository-wide absence.\n\n");
            }
            for citation in &finding.evidence {
                let source = packet
                    .and_then(|p| p.evidence.sources.iter().find(|s| s.id == citation.source));
                let Some(source) = source else {
                    out.push_str("Source artifact unavailable; this citation cannot be resolved locally.\n\n");
                    continue;
                };
                if digest(source.content.as_bytes())? != source.sha256 {
                    return Err("evidence report source hash mismatch".into());
                }
                let Some(position) = source.content.find(&citation.quote) else {
                    return Err("evidence report citation not present in saved source".into());
                };
                let origin = packet
                    .and_then(|p| {
                        p.coverage
                            .iter()
                            .flat_map(|c| &c.shown)
                            .find(|w| w.excerpt == source.id)
                    })
                    .map(|w| w.first_line)
                    .unwrap_or(1);
                let first = origin
                    + source.content[..position]
                        .bytes()
                        .filter(|b| *b == b'\n')
                        .count();
                let last = first + citation.quote.bytes().filter(|b| *b == b'\n').count();
                if let Some(link) = url(&source.repo, &source.revision, &source.path, first, last) {
                    writeln!(
                        out,
                        "[{}:{}–{}]({link}) · source `{}`\n",
                        text(&source.path),
                        first,
                        last,
                        text(&source.id)
                    )
                    .unwrap();
                } else if source.revision == "local-working-tree" {
                    writeln!(
                        out,
                        "{}:{}–{} · source `{}` (uncommitted local overlay)\n",
                        text(&source.path),
                        first,
                        last,
                        text(&source.id)
                    )
                    .unwrap();
                } else {
                    writeln!(
                        out,
                        "{} · source `{}` (invalid link provenance)\n",
                        text(&source.path),
                        text(&source.id)
                    )
                    .unwrap();
                }
                out.push_str(&quoted(&citation.quote));
                out.push('\n');
            }
        }
        out.push_str("### Missing coverage / next verification\n\n");
        for gap in &grade.gaps {
            writeln!(out, "- {}", text(gap)).unwrap();
        }
        out.push('\n');
    }
    if !judged {
        out.push_str("## No accepted judge verdict\n\nA plan, partial explanation or failed request is not an ADR pass or fail. Inspect the failure and event journal before drawing conclusions.\n\n");
    }
    out.push_str("## Interpretation limits\n\nExact quotations and local hashes validate artifact consistency, not semantic entailment or executed coverage. Jev's interpretation remains model judgment. Excerpt omissions are not proof that tests do not exist elsewhere.\n\n## Saved artifacts\n\n");
    for name in [
        "events.jsonl",
        "report.json",
        "cost-plan.json",
        "adr-ratings.json",
        "explain.md",
        "judge-packet.json",
        "evidence.json",
    ] {
        if directory.join(name).is_file() {
            writeln!(out, "- [{name}]({name})").unwrap();
        }
    }
    let mut traces = std::fs::read_dir(directory)
        .map_err(|_| "cannot list private evidence artifacts")?
        .take(256)
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_ok_and(|t| t.is_file()))
        .filter_map(|entry| entry.file_name().into_string().ok())
        .filter(|name| {
            name.bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
                && (name.ends_with("-response.json")
                    || name.ends_with("-receipt.json")
                    || name.ends_with("-started.json"))
        })
        .collect::<Vec<_>>();
    traces.sort();
    for name in traces {
        writeln!(out, "- [{name}]({name})").unwrap();
    }
    crate::credential_check(&out)?;
    let path = directory.join("evidence.md");
    save(&path, out.as_bytes())?;
    Ok(path)
}
pub fn eval_index(directory: &Path, cases: &[Value]) -> Result<()> {
    let mut out=String::from("# Private evaluation evidence\n\nSource inspection only; no browser tests were executed. Dry-run planning is not a judge verdict.\n\n- [Live invocation journal](events.jsonl)\n- [Evaluation JSON](eval.json)\n\n## Cases\n\n");
    for case in cases {
        let id = case["case"].as_str().unwrap_or("");
        if id.is_empty()
            || !id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-".contains(&b))
        {
            return Err("invalid case evidence link".into());
        }
        let label = text(id);
        if directory.join(id).join("evidence.md").is_file() {
            writeln!(
                out,
                "- [{label}]({id}/evidence.md) — {}",
                text(case["actual"].as_str().unwrap_or("error"))
            )
            .unwrap();
        } else {
            writeln!(
                out,
                "- {label} — no judge report; see the invocation journal and `{id}/error.json`."
            )
            .unwrap();
        }
    }
    save(&directory.join("evidence.md"), out.as_bytes())
}
pub fn existing(directory: &Path) -> Result<PathBuf> {
    let value: Value = serde_json::from_str(&read_bounded(
        &directory.join("report.json"),
        crate::MAX_BYTES,
    )?)
    .map_err(|_| "invalid saved report JSON")?;
    let report: RunReport = serde_json::from_value(value.get("report").unwrap_or(&value).clone())
        .map_err(|_| "invalid saved report schema")?;
    let packet = if directory.join("judge-packet.json").is_file() {
        Some(
            serde_json::from_str::<Packet>(&read_bounded(
                &directory.join("judge-packet.json"),
                crate::MAX_BYTES,
            )?)
            .map_err(|_| "invalid saved packet")?,
        )
    } else if directory.join("evidence.json").is_file() {
        let evidence: Evidence = serde_json::from_str(&read_bounded(
            &directory.join("evidence.json"),
            crate::MAX_BYTES,
        )?)
        .map_err(|_| "invalid saved evidence")?;
        Some(Packet {
            evidence,
            coverage: vec![],
            changed_tests: vec![],
        })
    } else {
        None
    };
    write(
        directory,
        &report,
        packet.as_ref(),
        report.report_mode.is_empty(),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn untrusted_prose_cannot_create_links_or_html_and_fences_cannot_close() {
        let escaped = text("![fetch](https://invalid.example) <img src=x> `code`");
        assert!(!escaped.contains("![fetch]") && !escaped.contains("<img"));
        assert!(quoted("```\n<script>bad</script>").starts_with("````\n"));
        assert!(url("o/r", &"a".repeat(40), "src/a b.ts", 5, 8)
            .unwrap()
            .contains("a%20b.ts#L5-L8"));
        assert!(url("bad/repo/extra", "main", "src/a.ts", 1, 1).is_none());
    }
}
