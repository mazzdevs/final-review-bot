"""Offline black-box tests; no real credentials, network or paid models."""
import json
import os
from pathlib import Path
import stat
import subprocess
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[1]
BINARY = Path(os.environ.get("FRB_TEST_BINARY", ROOT / "target/debug/final-review-bot"))
GH = r'''#!/usr/bin/env python3
import json,sys
mode=__MODE__
a=sys.argv[1:]
assert a[0]=='api'
p=a[1]
if '/compare/' in p:
 print(json.dumps({'merge_base_commit':{'sha':('c' if mode=='base_ahead' else 'b')*40}}))
elif '/pulls/' in p and '/files?' in p:
 print(json.dumps([{'filename':'src/widget.ts','status':'added'},{'filename':'e2e/widget.test.ts','status':'added'}]))
elif '/pulls/' in p and 'Accept: application/vnd.github.diff' in a:
 print('diff --git a/src/widget.ts b/src/widget.ts\nnew file mode 100644\n@@ -0,0 +1 @@\n+export const enabled = true;\ndiff --git a/e2e/widget.test.ts b/e2e/widget.test.ts\nnew file mode 100644\n@@ -0,0 +1 @@\n+test("explicit ON", () => mockFlag("sample", true));'.replace('+export const enabled = true;', '+' + 'export const enabled = true;' * (12000 if mode=='large_source' else 1)))
elif '/pulls/' in p:
 print(json.dumps({'head':{'sha':'a'*40},'base':{'sha':'b'*40},'changed_files':3 if mode=='missing_file' else 2,'additions':2,'deletions':0,'body':'Green CI is an author claim.','title':'Synthetic feature'}))
elif '/contents/adr/' in p:
 if mode=='missing_rubric': sys.exit(1)
 print('## Decision\nRequire explicit ON E2E injection and honest evidence, not a passive default. Every applicable coverage requirement must be demonstrated.\n## Example\nDO_NOT_LEAK_NEGATIVE_CASE')
elif '/contents/src/widget.ts?' in p:
 print('export const enabled = true;' * (12000 if mode=='large_source' else 1))
elif '/contents/e2e/widget.test.ts?' in p:
 print('test("explicit ON", () => mockFlag("sample", true));')
else: sys.exit(1)
'''
CURL = r'''#!/usr/bin/env python3
import json,os,sys
mode=__MODE__
assert sys.argv[1:]==['--disable','--config','-']
assert 'OPENROUTER_API_KEY' not in os.environ and 'GH_TOKEN' not in os.environ
config=sys.stdin.read()
if 'https://openrouter.ai/api/v1/models"' in config:
 assert 'fake-openrouter-key' not in config
 prices={'prompt':'0.000002','completion':'0.00001'}
 if mode=='expensive': prices={'prompt':'0.01','completion':'0.01'}
 if mode=='case_budget': prices={'prompt':'0.00001','completion':'0.00003'}
 data=[{'id':'synthetic/explainer','pricing':prices},{'id':'typesafe/jev-router','pricing':{'prompt':'-1','completion':'-1'}}]
 if mode=='missing_price': data=[]
 print(json.dumps({'data':data})+'\n200');sys.exit(0)
assert 'fake-openrouter-key-not-a-credential' in config
assert 'https://openrouter.ai/api/v1/chat/completions' in config
assert 'proto = "=https"' in config
assert len(config)<16384
assert 'max-time = 900' in config if mode=='timeout_override' else 'max-time = 300' in config
line=next(s for s in config.splitlines() if s.startswith('data-binary = '))
filename=json.loads(line[len('data-binary = '):])
assert filename.startswith('@')
assert os.stat(filename[1:]).st_mode & 0o777 == 0o600
with open(filename[1:]) as f: body=json.load(f)
from pathlib import Path
journal=Path(filename[1:]).parent/'events.jsonl'
if not journal.exists(): journal=journal.parent.parent/'events.jsonl'
rows=[json.loads(line) for line in journal.read_text().splitlines()]
assert rows[-1]['event']=='model_request_started'
assert rows[-1]['data']['call']==int(Path(filename[1:]).name.split('-')[1])
assert 'fake-openrouter-key-not-a-credential' not in journal.read_text()
user=json.loads(body['messages'][1]['content'])
assert 'DO_NOT_LEAK_NEGATIVE_CASE' not in json.dumps(user)
assert 'TOP_SECRET_EVAL_EXPECTATION' not in json.dumps(user)
trace=__TRACE__
with open(trace,'a') as f: f.write(json.dumps({'model':body['model'],'judge':'response_format' in body})+'\n')
if mode=='http': print('{"error":"do not echo raw server body"}\n429'); sys.exit(0)
if mode=='network_timeout': sys.exit(28)
if 'response_format' not in body:
 content='src/widget.ts enables the new behavior for this synthetic feature.\ne2e/widget.test.ts uses the explicit ON test to mock the flag before checking behavior.\nThe assertions inspect outcomes without claiming any actual test execution.'
 if mode=='short': content='Only a short explanation exists here.'
 if mode=='missing_test': content=content.replace('explicit ON', 'the feature')
 finish='length' if mode=='summary_length' else 'stop'
else:
 s=next(x for x in user['evidence']['sources'] if x['kind']=='head_source' and x['path'].startswith('e2e/'))
 failed=mode=='fail' or (mode=='eval' and user['evidence']['prs'][0]['reference']['number']==1)
 findings=[{'criterion':c,'status':'missing' if failed and i==0 else 'met','explanation':'The provided pinned source establishes this criterion for the synthetic test.','summary_quotes':[user['explanation_untrusted'].splitlines()[1]],'evidence':[] if failed and i==0 else [{'source':s['id'],'quote':s['content'].strip()}]} for i,c in enumerate(user['criteria'])]
 grade={'verdict':'fail' if failed else 'pass','score':2 if failed else 9,'reasoning':'These pinned snippets support the independent synthetic review outcome.','findings':findings,'gaps':['Explicit ON verification missing'] if failed else []}
 if mode=='bad_quote': grade['findings'][0]['evidence'][0]['quote']='This quotation was invented and is absent.'
 if mode=='bad_score': grade['score']=11
 if mode=='bad_summary_quote': grade['findings'][0]['summary_quotes']=['This claim was invented and is not in the actual explanation.']
 if mode=='missing_summary_link': grade['findings'][0]['summary_quotes']=[]
 if mode=='extra_field': grade['auto_approve']=True
 content=json.dumps(grade)
 finish='length' if mode=='judge_length' else 'stop'
usage={'cost':0.70 if mode=='overrun' else 0.001,'total_tokens':80}
if mode=='unpriced': usage.pop('cost')
print(json.dumps({'model':body['model'],'choices':[{'finish_reason':finish,'message':{'content':content}}],'usage':usage})+'\n200')
'''


class Cli(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory(prefix="frb-test-", dir=os.environ.get("TMPDIR", str(Path.home())))
        self.addCleanup(self.tmp.cleanup)
        self.home = Path(self.tmp.name)
        self.bin = self.home / "bin"
        self.bin.mkdir()
        self.trace = self.home / "trace.jsonl"
        self.env = {"PATH": f"{self.bin}:/usr/bin:/bin", "HOME": str(self.home),
                    "OPENROUTER_API_KEY": "fake-openrouter-key-not-a-credential",
                    "GH_TOKEN": "fake-github-key-not-a-credential",
                    "PI_PROVIDER": "openrouter", "PI_MODEL": "synthetic/explainer"}

    def scripts(self, mode):
        for name, script in [("gh", GH), ("curl", CURL)]:
            path = self.bin / name
            path.write_text(script.replace("__MODE__", repr(mode)).replace("__TRACE__", repr(str(self.trace))))
            path.chmod(0o700)

    def run_cli(self, *args):
        return subprocess.run([str(BINARY), *args], env=self.env, capture_output=True, text=True, timeout=15)

    def review(self, mode="pass", *extra):
        self.scripts(mode)
        return self.run_cli("run", "--pr", "synthetic/example#1", "--out-dir", str(self.home / "out"),
                            "--max-calls", "2", *extra)

    def calls(self):
        return [json.loads(line) for line in self.trace.read_text().splitlines()] if self.trace.exists() else []

    def test_help_and_workflow_need_no_credentials(self):
        self.env = {"PATH": "/usr/bin:/bin"}
        for args in [("--help",), ("--version",), ("workflow",), ("run", "--help")]:
            self.assertEqual(self.run_cli(*args).returncode, 0)

    def test_complete_workflow_and_private_artifacts(self):
        result = self.review()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual([r["judge"] for r in self.calls()], [False, True])
        self.assertEqual(stat.S_IMODE((self.home / "out").stat().st_mode), 0o700)
        for path in (self.home / "out").iterdir():
            self.assertEqual(stat.S_IMODE(path.stat().st_mode), 0o600)
        report = json.loads((self.home / "out/report.json").read_text())["report"]
        self.assertEqual(report["outcome"], "pass")
        self.assertEqual(report["tasks"][0]["meaningful_lines"], 3)
        self.assertNotIn(self.env["OPENROUTER_API_KEY"], result.stdout + result.stderr)

    def test_changed_test_title_cannot_be_silently_skipped(self):
        result = self.review('missing_test')
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(len(self.calls()), 1)
        report = json.loads((self.home / 'out/report.json').read_text())
        self.assertIn('static test title', report['report']['error'])

    def test_explicit_context_overrides_changed_file_excerpt_selection(self):
        result = self.review('pass', '--context-path', 'src/widget.ts')
        self.assertEqual(result.returncode, 0, result.stderr)
        packet = json.loads((self.home / 'out/explanation-packet.json').read_text())
        sources = [s for s in packet['evidence']['sources'] if s['path'] == 'src/widget.ts']
        self.assertEqual(len(sources), 1)
        self.assertEqual(sources[0]['kind'], 'context_source')
        self.assertIn('export const enabled', sources[0]['content'])

    def test_repo_scoped_context_is_not_applied_to_other_prs(self):
        result = self.review('pass', '--pr', 'synthetic/other#2', '--context-path', 'synthetic/example::src/widget.ts')
        self.assertEqual(result.returncode, 0, result.stderr)
        evidence = json.loads((self.home / 'out/evidence.json').read_text())
        contexts = [s for s in evidence['sources'] if s['kind'] == 'context_source']
        self.assertEqual(len(contexts), 1)
        self.assertEqual(contexts[0]['repo'], 'synthetic/example')
        self.assertEqual(contexts[0]['path'], 'src/widget.ts')

    def test_unknown_repo_context_is_rejected_before_spend(self):
        result = self.review('pass', '--context-path', 'unknown/repo::src/widget.ts')
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(self.calls(), [])
        self.assertIn('selected PR repository', result.stderr)

    def test_oversized_packets_fail_before_any_paid_call(self):
        result = self.review('large_source')
        self.assertEqual(result.returncode, 2, result.stderr)
        self.assertEqual(self.calls(), [])
        report = json.loads((self.home / 'out/report.json').read_text())
        self.assertIn('packet', report['report']['error'])

    def test_timeout_override_is_validated_passed_and_recorded(self):
        result = self.review('timeout_override', '--timeout-seconds', '900')
        self.assertEqual(result.returncode, 0, result.stderr)
        started = json.loads((self.home / 'out/call-01-started.json').read_text())
        self.assertEqual(started['timeout_seconds'], 900)
        for args in [('29',), ('1801',), ('bad',), ('300', '--timeout-seconds', '600')]:
            invalid = self.run_cli('run', '--timeout-seconds', *args)
            self.assertEqual(invalid.returncode, 2)
        self.assertEqual(len(self.calls()), 2)

    def test_failed_request_records_unknown_billing_and_safe_exit_status(self):
        result = self.review('network_timeout')
        self.assertEqual(result.returncode, 2, result.stderr)
        report = json.loads((self.home / 'out/report.json').read_text())
        self.assertIn('exit status: 28', report['report']['error'])
        self.assertEqual(report['meter_cumulative']['unpriced_calls'], 1)
        self.assertEqual(len(self.calls()), 1)
        self.assertNotIn(self.env['OPENROUTER_API_KEY'], json.dumps(report))

    def test_negative_is_failed_review_not_operational_success(self):
        result = self.review("fail")
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(json.loads(result.stdout)["outcome"], "fail")

    def test_bad_quotes_scores_schema_and_truncated_judges_fail_closed(self):
        for mode in ["bad_quote", "bad_summary_quote", "missing_summary_link", "bad_score", "extra_field", "judge_length"]:
            with self.subTest(mode=mode):
                # Each invocation needs a fresh output directory.
                self.scripts(mode)
                result = self.run_cli("run", "--pr", "synthetic/example#1", "--out-dir", str(self.home / mode))
                self.assertEqual(result.returncode, 2, result.stderr)
                self.assertEqual(json.loads(result.stdout)["outcome"], "error")

    def test_short_or_truncated_summary_never_reaches_judge(self):
        for mode in ["short", "summary_length"]:
            self.scripts(mode)
            self.trace.unlink(missing_ok=True)
            result = self.run_cli("run", "--pr", "synthetic/example#1", "--out-dir", str(self.home / mode), "--max-calls", "2")
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertTrue(all(not call["judge"] for call in self.calls()))

    def test_http_failure_no_automatic_retry_or_raw_error_echo(self):
        result = self.review("http")
        self.assertEqual(result.returncode, 2)
        self.assertEqual(len(self.calls()), 1)
        self.assertNotIn("do not echo raw server body", result.stdout + result.stderr)

    def test_missing_files_and_rubric_fail_before_spend(self):
        for mode in ["missing_file", "missing_rubric"]:
            self.scripts(mode)
            result = self.run_cli("run", "--pr", "synthetic/example#1", "--out-dir", str(self.home / mode))
            self.assertEqual(result.returncode, 2)
            self.assertEqual(self.calls(), [])

    def test_merge_base_is_not_assumed_to_be_base_branch_tip(self):
        result = self.review("base_ahead")
        self.assertEqual(result.returncode, 0, result.stderr)
        evidence = json.loads((self.home / "out/evidence.json").read_text())
        self.assertEqual(evidence["prs"][0]["base"], "c" * 40)
        self.assertEqual(evidence["prs"][0]["base_branch_head"], "b" * 40)

    def test_wrong_head_stops_before_spend(self):
        result = self.review("pass", "--expect-head", "c" * 40)
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.calls(), [])

    def test_existing_directory_is_not_overwritten(self):
        (self.home / "out").mkdir()
        result = self.review()
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.calls(), [])

    def test_no_implicit_model_mapping_or_blank_credentials(self):
        self.env["PI_PROVIDER"] = "other-provider"
        result = self.review()
        self.assertEqual(result.returncode, 2)
        self.assertEqual(self.calls(), [])

    def test_live_journal_and_human_readable_evidence_are_saved(self):
        result = self.review()
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [json.loads(s) for s in (self.home / 'out/events.jsonl').read_text().splitlines()]
        self.assertEqual([r['sequence'] for r in rows], list(range(1, len(rows) + 1)))
        self.assertEqual(rows[0]['event'], 'run_started')
        self.assertEqual(rows[-1]['event'], 'run_completed')
        names = [r['event'] for r in rows]
        self.assertLess(names.index('snapshot_started'), names.index('snapshot_completed'))
        self.assertEqual(names.count('model_request_started'), 2)
        self.assertEqual(names.count('model_response_received'), 2)
        self.assertIn('judge_validated', names)
        self.assertTrue(all(isinstance(r['timestamp_unix_ms'], int) for r in rows))
        evidence = (self.home / 'out/evidence.md').read_text()
        self.assertIn('Explanation claims assessed', evidence)
        self.assertIn('explicit ON', evidence)
        self.assertIn('/blob/' + 'a' * 40 + '/e2e/widget.test.ts#L1-L1', evidence)
        self.assertIn('Pinned rubric:', evidence)
        self.assertIn('no browser tests', evidence)
        self.assertEqual(stat.S_IMODE((self.home / 'out/evidence.md').stat().st_mode), 0o600)
        self.assertEqual(stat.S_IMODE((self.home / 'out/events.jsonl').stat().st_mode), 0o600)

    def test_rejected_summary_claim_has_journal_and_no_accepted_verdict(self):
        result = self.review('bad_summary_quote')
        self.assertEqual(result.returncode, 2, result.stderr)
        rows = [json.loads(s) for s in (self.home / 'out/events.jsonl').read_text().splitlines()]
        self.assertNotIn('judge_validated', [r['event'] for r in rows])
        self.assertEqual(rows[-1]['data']['outcome'], 'error')
        evidence = (self.home / 'out/evidence.md').read_text()
        self.assertIn('No accepted judge verdict', evidence)
        self.assertIn('ld-e2e-response.json', evidence)
        self.assertIn('exact explanation excerpt', evidence)

    def test_dry_run_journal_has_no_model_request_events(self):
        result = self.review('pass', '--dry-run')
        self.assertEqual(result.returncode, 0, result.stderr)
        rows = [json.loads(s) for s in (self.home / 'out/events.jsonl').read_text().splitlines()]
        self.assertIn('cost_plan_admitted', [r['event'] for r in rows])
        self.assertNotIn('model_request_started', [r['event'] for r in rows])
        self.assertIn('No accepted judge verdict', (self.home / 'out/evidence.md').read_text())
        self.assertEqual(self.calls(), [])

    def test_dry_run_plans_both_calls_without_a_key_or_generation(self):
        self.env.pop('OPENROUTER_API_KEY')
        result = self.review('pass', '--dry-run')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['outcome'], 'planned')
        self.assertEqual(self.calls(), [])
        plan = json.loads((self.home / 'out/cost-plan.json').read_text())
        self.assertEqual(plan['planned_paid_calls'], 2)
        self.assertLess(plan['estimated_total_usd'], 0.49)
        self.assertFalse(plan['billing_cap_guaranteed'])
        self.assertIn('UNKNOWN Jev routing price', result.stderr)
        self.assertTrue(plan['estimates'][1]['price']['assumed'])
        self.assertEqual(list((self.home / 'out').glob('call-*-started.json')), [])

    def test_whole_plan_price_and_call_limits_block_before_first_payment(self):
        for mode, extra in [('expensive', []), ('missing_price', []), ('pass', ['--budget-usd', '0.01']), ('pass', ['--max-calls', '1'])]:
            self.scripts(mode)
            result = self.run_cli('run', '--pr', 'synthetic/example#1', '--out-dir', str(self.home / (mode + str(len(extra)))), *extra)
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertEqual(self.calls(), [])
        for invalid in ['0', '0.50', '5', 'NaN', 'inf']:
            self.assertEqual(self.run_cli('run', '--budget-usd', invalid).returncode, 2)

    def test_actual_cost_overrun_and_unknown_billing_stop_before_judge(self):
        for mode in ['overrun', 'unpriced']:
            self.scripts(mode)
            self.trace.unlink(missing_ok=True)
            result = self.run_cli('run', '--pr', 'synthetic/example#1', '--out-dir', str(self.home / mode))
            self.assertEqual(result.returncode, 2, result.stderr)
            self.assertEqual(len(self.calls()), 1)
            report = json.loads((self.home / mode / 'report.json').read_text())
            meter = report['meter_cumulative']
            self.assertGreater(meter['committed_usd'], 0)
            self.assertEqual(meter['unpriced_calls'], 1 if mode == 'unpriced' else 0)
            self.assertTrue(list((self.home / mode).glob('call-*-overrun-response.txt')))

    def test_reservations_are_shared_by_eval_cases(self):
        self.scripts('case_budget')
        cases = {'version': 1, 'cases': [
            {'id': str(n), 'prs': [f'synthetic/example#{n}'], 'heads': ['a' * 40], 'expected': 'pass'} for n in [1, 2]]}
        path = self.home / 'cases.json'
        path.write_text(json.dumps(cases))
        result = self.run_cli('eval', '--cases', str(path), '--out-dir', str(self.home / 'out'))
        self.assertEqual(result.returncode, 1, result.stderr)
        self.assertEqual(len(self.calls()), 2)
        report = json.loads((self.home / 'out/eval.json').read_text())
        self.assertIn('whole-plan estimate', report['cases'][1]['error'])
        self.assertFalse(report['all_matched'])

    def test_eval_dry_run_is_not_expected_label_validation(self):
        self.scripts('pass')
        cases = {'version': 1, 'cases': [
            {'id': str(n), 'prs': [f'synthetic/example#{n}'], 'heads': ['a' * 40], 'expected': 'fail'} for n in [1, 2]]}
        path = self.home / 'cases.json'
        path.write_text(json.dumps(cases))
        result = self.run_cli('eval', '--cases', str(path), '--out-dir', str(self.home / 'out'), '--dry-run')
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads((self.home / 'out/eval.json').read_text())
        self.assertIsNone(report['all_matched'])
        self.assertTrue(report['all_planned'])
        self.assertTrue(all(c['matched'] is None for c in report['cases']))
        self.assertEqual(self.calls(), [])

    def test_expected_eval_labels_are_not_model_input(self):
        self.scripts("eval")
        cases = {"version": 1, "cases": [
            {"id": "TOP_SECRET_EVAL_EXPECTATION_1", "prs": ["synthetic/example#1"], "heads": ["a" * 40], "expected": "fail", "max_score": 3},
            {"id": "TOP_SECRET_EVAL_EXPECTATION_2", "prs": ["synthetic/example#2"], "heads": ["a" * 40], "expected": "pass", "min_score": 8}]}
        path = self.home / "cases.json"
        path.write_text(json.dumps(cases))
        result = self.run_cli("eval", "--cases", str(path), "--out-dir", str(self.home / "out"), "--max-calls", "4")
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertTrue(json.loads(result.stdout)["all_matched"])
        self.assertEqual(len(self.calls()), 4)
        self.assertTrue((self.home / 'out/events.jsonl').is_file())
        self.assertIn('TOP\\_SECRET\\_EVAL\\_EXPECTATION', (self.home / 'out/evidence.md').read_text())
        self.assertTrue((self.home / 'out/TOP_SECRET_EVAL_EXPECTATION_1/evidence.md').is_file())


if __name__ == "__main__":
    unittest.main()
