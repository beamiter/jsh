"""Real HTTP + actual jagent validator + detached Git commit + frozen evaluation."""
import copy
import importlib.util
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import threading
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import patch

from test_research_bridge import BridgeFixture, b, r

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts' / 'jsh_research_auto.py'
SPEC = importlib.util.spec_from_file_location('jsh_research_auto', SCRIPT)
a = importlib.util.module_from_spec(SPEC)
SPEC.loader.exec_module(a)


class ModelHandler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def do_POST(self):
        raw = self.rfile.read(int(self.headers['Content-Length']))
        body = json.loads(raw)
        self.server.calls.append(body)
        self.server.auth.append(self.headers.get('Authorization'))
        if self.server.callback:
            self.server.callback()
        if any(key in body for key in getattr(self.server, 'reject_fields', ())):
            self.send_response(400)
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        mode = self.server.mode
        if mode == 'delay':
            # Hold the request until teardown, past the native subprocess's
            # 30-second guard. Only the client can end this exchange early.
            self.server.release_response.wait(35)
            return
        if mode == 'redirect':
            self.send_response(307)
            self.send_header('Location', '/must-not-follow')
            self.send_header('Content-Length', '0')
            self.end_headers()
            return
        data = json.loads(body['messages'][1]['content'])['untrusted_authoring_input']
        context, source = data['context'], data['files'][0]
        score = float(re.search(r'SCORE\s*=\s*([0-9.]+)', source['content'])[1])
        content = 'SCORE = %s%s' % (score - 1, getattr(self.server, 'line_ending', '\n'))
        if mode == 'fail_eval':
            content = "raise RuntimeError('candidate failure')\n"
        plan = {'schema_version': 1, 'campaign_id': context['campaign_id'], 'manifest_digest': context['manifest_digest'],
                'expected_revision': context['revision'], 'base_commit': context['best']['commit'],
                'hypothesis': getattr(self.server, 'hypothesis', 'Reduce synthetic loss'),
                'edits': [{'path': source['path'], 'before_blob': source['blob'], 'content': content}]}
        if mode == 'invalid':
            plan['edits'][0]['path'] = 'evaluate.py'
        if mode == 'oversize_proposal':
            plan['hypothesis'] = 'Synthetic ' + '\x7f' * 6000
        if mode == 'noop':
            plan['edits'][0]['content'] = source['content']
        response = {'choices': [{'index': 0, 'finish_reason': 'length' if mode == 'length' else 'stop',
                                 'message': {'role': 'assistant', 'content': json.dumps(plan)}}]}
        encoded = b'x' * (a.MAX_RESPONSE + 1) if mode == 'oversize' else json.dumps(response).encode()
        self.send_response(200)
        self.send_header('Content-Type', 'application/json')
        self.send_header('Content-Length', str(len(encoded)))
        self.end_headers()
        try:
            self.wfile.write(encoded)
        except (BrokenPipeError, ConnectionResetError):
            pass


class AutoFixture(BridgeFixture):
    def setUp(self):
        super().setUp()
        self.server = ThreadingHTTPServer(('127.0.0.1', 0), ModelHandler)
        self.server.calls, self.server.auth = [], []
        self.server.mode, self.server.callback = 'valid', None
        self.server.release_response = threading.Event()
        thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        thread.start()
        self.addCleanup(self.server.server_close)
        self.addCleanup(self.server.shutdown)
        self.addCleanup(self.server.release_response.set)
        self.config = {'schema_version': 1, 'endpoint': 'http://127.0.0.1:%d/v1/chat/completions' % self.server.server_port,
                       'model': 'test-flint', 'source_paths': ['candidate.py'], 'max_attempts': 5, 'max_output_tokens': 4096,
                       'max_tokens_per_call': 256, 'request_timeout_seconds': 5, 'max_seconds': 1000, 'max_failures': 2}
        self.loop = a.AutoLoop(r, b, self.store.root, os.environ.get('JSH_RESEARCH_BINARY'))

    def ready(self):
        self.baseline()
        self.loop.initialize(self.config)

    def native(self, *args):
        return subprocess.run([os.environ['JSH_RESEARCH_BINARY'], 'research', '--root', str(self.store.root), *args],
                              cwd=self.base, capture_output=True, text=True, timeout=30)


class AutoConfigTests(AutoFixture):
    def test_initialize_is_offline_and_never_resets_budget(self):
        self.ready()
        self.assertEqual(len(self.server.calls), 0)
        self.assertEqual(self.loop.state_path.stat().st_mode & 0o777, 0o600)
        with self.assertRaises(r.ResearchError):
            self.loop.initialize(self.config)

    def test_initialize_rejects_an_author_input_that_cannot_fit(self):
        self.baseline()
        with patch.object(a, 'MAX_INPUT', 128), self.assertRaisesRegex(r.ResearchError, 'author input is too large'):
            self.loop.initialize(self.config)
        self.assertFalse(self.loop.state_path.exists())
        self.assertEqual(self.server.calls, [])

    def test_oversized_author_input_stops_without_reserving_an_attempt(self):
        self.ready()
        ledgers = (self.store.state_path, self.loop.state_path, self.bridge.identity_path)
        before = [path.read_bytes() for path in ledgers]
        with patch.object(a, 'MAX_INPUT', 128), patch.object(self.loop, 'native') as native:
            preflight = self.loop.preflight()
            result = self.loop.run(limit=2, execute=True)
        self.assertEqual(preflight['reason'], 'author_input_too_large')
        self.assertEqual(result['stop_reason'], 'author_input_too_large')
        self.assertEqual(result['attempts'], [])
        self.assertEqual(result['charged_seconds'], 0)
        self.assertEqual(result['reserved_output_tokens'], 0)
        self.assertIsNone(self.loop._attempt_deadline)
        self.assertEqual(list(self.loop.directory.glob('attempt-*')), [])
        self.assertEqual([path.read_bytes() for path in ledgers], before)
        self.assertEqual(self.server.calls, [])
        native.assert_not_called()

        with patch.object(self.loop, 'native', side_effect=r.ResearchError('fixture validation failure')):
            self.assertEqual(self.loop.preflight()['reason'], 'validator_check_failed')
        self.assertEqual([path.read_bytes() for path in ledgers], before)

    def test_input_capacity_check_reuses_sources_and_keeps_native_failure_accounting(self):
        self.ready()
        with patch.object(a, 'MAX_INPUT', 16 * 1024), \
             patch.object(self.loop, 'sources', wraps=self.loop.sources) as sources, \
             patch.object(self.loop, 'native', side_effect=r.ResearchError('fixture validation failure')) as native:
            result = self.loop.run(execute=True)
        sources.assert_called_once()
        native.assert_called_once()
        self.assertEqual(result['attempts'][0]['failure_code'], 'preparation_failed')
        self.assertEqual(result['reserved_output_tokens'], 256)
        self.assertTrue((self.loop.directory / 'attempt-000001' / 'author-input.json').is_file())
        self.assertEqual(self.server.calls, [])

    def test_remote_http_credentials_and_ambiguous_endpoints_are_rejected(self):
        self.baseline()
        for endpoint in ('http://localhost:8080/v1/chat/completions', 'http://192.0.2.1/v1/chat/completions',
                         'https://example.com/v1/chat/completions', 'http://user:pass@127.0.0.1/v1/chat/completions',
                         'http://127.0.0.1/v1/chat/completions?key=secret', 'file:///tmp/model'):
            with self.subTest(endpoint=endpoint), self.assertRaises(r.ResearchError):
                self.loop.initialize({**self.config, 'endpoint': endpoint})
        self.assertEqual(len(self.server.calls), 0)

    def test_remote_https_needs_explicit_permission_but_init_never_calls_it(self):
        self.baseline()
        self.loop.initialize({**self.config, 'endpoint': 'https://example.com/v1/chat/completions'}, allow_remote=True)
        self.assertTrue(self.loop.load()['config']['allow_remote'])
        self.assertEqual(len(self.server.calls), 0)

    def test_sources_must_be_selected_regular_editable_files(self):
        self.baseline()
        for paths in ([], ['evaluate.py'], ['missing.py'], ['../candidate.py'], ['candidate.py', 'candidate.py']):
            with self.subTest(paths=paths), self.assertRaises((r.ResearchError, ValueError)):
                self.loop.initialize({**self.config, 'source_paths': paths})

    def test_selected_source_names_reject_controls_and_whitespace_only(self):
        invalid = ('src/escape\x1b.py', 'src/next-line\x85.py', '\u2003')
        valid = 'src/測試 file.py'
        (self.repo / 'src').mkdir()
        for path in (*invalid, valid):
            (self.repo / path).write_text('# inert tracked source\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'Add literal UTF-8 paths')
        self.manifest['editable_paths'].extend(('src', '\u2003'))
        self.baseline()

        for path in invalid:
            with self.assertRaisesRegex(r.ResearchError, 'invalid selected source path', msg=repr(path)):
                self.loop.initialize({**self.config, 'source_paths': [path]})
            self.assertFalse(self.loop.state_path.exists())
        self.loop.initialize({**self.config, 'source_paths': [valid]})
        self.assertEqual(self.loop.load()['config']['source_paths'], [valid])
        self.assertEqual(self.server.calls, [])

    def test_existing_invalid_source_config_cannot_reserve_an_attempt(self):
        path = 'src/escape\x1b.py'
        (self.repo / 'src').mkdir()
        (self.repo / path).write_text('# inert tracked source\n')
        self.git('add', '.')
        self.git('commit', '-qm', 'Add selected source fixture')
        self.manifest['editable_paths'].append('src')
        self.ready()
        state = self.loop.load()
        state['config']['source_paths'] = [path]
        state['config_digest'] = r.digest(state['config'])
        self.loop.save(state)
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [file.read_bytes() for file in paths]

        with patch.object(self.loop, 'native') as native:
            self.assertEqual(self.loop.preflight()['reason'], 'sources_check_failed')
            with self.assertRaisesRegex(r.ResearchError, 'invalid selected source path'):
                self.loop.run(execute=True)
        native.assert_not_called()
        self.assertEqual(self.loop.report()['recent_attempts'], [])
        self.assertEqual(self.loop.summary()['attempts'], [])
        self.assertEqual(self.loop.recover()['attempts'], [])
        self.assertEqual([file.read_bytes() for file in paths], before)
        self.assertEqual(list(self.loop.directory.glob('attempt-*')), [])
        self.assertEqual(self.server.calls, [])

    def test_explicit_execution_is_required(self):
        self.ready()
        with self.assertRaisesRegex(r.ResearchError, '--execute'):
            self.loop.run()
        self.assertEqual(len(self.server.calls), 0)
        self.assertEqual(len(self.loop.load()['attempts']), 0)

    def test_author_input_keeps_the_newest_feedback_that_fits(self):
        self.ready()
        state = self.loop.load()
        state['attempts'] = [
            {'id': 'fixture-' + str(index), 'status': 'author_failed', 'stage': stage}
            for index, stage in enumerate(('prepare', 'model_request', 'validate_plan'), 1)
        ]
        campaign, context = self.loop.view()
        files = self.loop.sources(context, state['config'])
        files[0]['content'] += '# Résultat\n'
        records = self.loop.observations(state, campaign)
        before = copy.deepcopy((state, context, files, campaign))
        original = {'schema_version': 2, 'context': context, 'files': files, 'feedback': records}

        def wire_size(feedback):
            return len(r.canonical({**original, 'feedback': feedback}, ensure_ascii=False)) + 1

        for limit, retained in [(wire_size(records), records),
                                (wire_size(records) - 1, records[1:]),
                                (wire_size([]), [])]:
            with self.subTest(limit=limit), patch.object(a, 'MAX_INPUT', limit):
                prepared = self.loop.author_input(state, context, files, campaign)
                self.assertEqual(prepared, {**original, 'feedback': retained})
                self.assertLessEqual(len(r.canonical(prepared, ensure_ascii=False)) + 1, limit)

        with patch.object(a, 'MAX_INPUT', wire_size([]) - 1):
            with self.assertRaisesRegex(r.ResearchError, 'author input is too large'):
                self.loop.author_input(state, context, files, campaign)
        self.assertEqual((state, context, files, campaign), before)

    def test_configuration_digest_detects_tampering(self):
        self.ready()
        state = self.loop.load()
        state['config']['max_attempts'] = 100
        r.atomic_json(self.loop.state_path, state)
        with self.assertRaises(r.ResearchError):
            self.loop.load()

    def test_author_input_compacts_hypotheses_to_keep_recent_feedback(self):
        self.ready()
        state = self.loop.load()
        state['attempts'] = [{'id': 'fixture-1', 'status': 'author_failed', 'stage': 'prepare'}]
        campaign, context = self.loop.view()
        context['recent_trials'].append({**context['recent_trials'][0], 'id': 'e000001',
                                         'status': 'archived', 'parents': ['baseline'],
                                         'hypothesis': '🙂' * 512})
        context['budget']['trials_used'] = 2
        files = self.loop.sources(context, state['config'])
        records = self.loop.observations(state, campaign)
        value = {'schema_version': 2, 'context': context, 'files': files, 'feedback': records}
        cap = len(r.canonical(value, ensure_ascii=False)) + 1 - 1024

        with patch.object(a, 'MAX_INPUT', cap):
            prepared = self.loop.author_input(state, context, files, campaign)
        self.assertLessEqual(len(r.canonical(prepared, ensure_ascii=False)) + 1, cap)
        self.assertEqual(prepared['feedback'], records)
        self.assertEqual(prepared['files'], files)
        self.assertEqual(prepared['context']['recent_trials'][0], context['recent_trials'][0])
        self.assertLess(len(prepared['context']['recent_trials'][1]['hypothesis']), 512)
        self.assertEqual(context['recent_trials'][1]['hypothesis'], '🙂' * 512)

    def test_crash_recovery_keeps_reservation_without_model_replay(self):
        self.ready()
        state = self.loop.load()
        state['attempts'].append({'id': 'interrupted-1', 'status': 'running', 'stage': 'model_request', 'charged_seconds': 133})
        state['charged_seconds'], state['reserved_output_tokens'] = 133, 256
        self.loop.save(state)
        with self.assertRaisesRegex(r.ResearchError, 'auto-recover'):
            self.loop.run(execute=True)
        recovered = self.loop.recover()
        self.assertEqual(recovered['charged_seconds'], 133)
        self.assertEqual(recovered['reserved_output_tokens'], 256)
        self.assertEqual(recovered['attempts'][0]['status'], 'interrupted')
        self.assertEqual(len(self.server.calls), 0)

    def test_large_reservation_retains_actual_and_prior_attempt_charges(self):
        self.config['max_seconds'] = 1e18
        self.ready()
        state = self.loop.load()
        state['attempts'].append({'id': 'prior-attempt', 'status': 'author_failed', 'charged_seconds': 0.25})
        state.update(charged_seconds=0.25, reserved_output_tokens=self.config['max_tokens_per_call'])
        self.loop.save(state)
        clock = [1000.0]

        def fail_sources(*unused):
            clock[0] += 0.125
            raise r.ResearchError('fixture source failure')

        with patch.object(a.time, 'monotonic', side_effect=lambda: clock[0]), \
             patch.object(self.loop, 'reservation', return_value=1e17), \
             patch.object(self.loop, 'sources', side_effect=fail_sources):
            result = self.loop.run(execute=True)

        self.assertEqual([item['charged_seconds'] for item in result['attempts']], [0.25, 0.125])
        self.assertEqual(result['charged_seconds'], 0.375)
        self.assertEqual(self.loop.load()['charged_seconds'], 0.375)
        self.assertEqual(self.loop.recover()['charged_seconds'], 0.375)
        self.assertEqual(self.server.calls, [])

    def test_recovery_refuses_live_groups(self):
        self.ready()
        state = self.loop.load()
        state['attempts'].append({'id': 'interrupted-1', 'status': 'running', 'active_process_group': os.getpgrp()})
        self.loop.save(state)
        with self.assertRaises(r.ResearchError):
            self.loop.recover()

    def test_expected_queue_identity_prevents_running_unrelated_work(self):
        self.baseline()
        self.store.enqueue(self.proposal(self.candidate()))
        with self.assertRaisesRegex(r.ResearchError, 'queue'):
            r.step(self.store, expected_trial_id='e000099')
        self.assertEqual(self.store.load()['trials'][-1]['status'], 'queued')


@unittest.skipUnless(os.environ.get('JSH_RESEARCH_BINARY'), 'requires compiled jsh binary')
class AutoNativeTests(AutoFixture):
    def test_git_crlf_checkout_keeps_the_exact_lf_edit(self):
        self.git('config', 'core.autocrlf', 'false')
        self.git('config', 'core.eol', 'lf')
        (self.repo / '.gitattributes').write_text('candidate.py text eol=crlf\n')
        source = b'SCORE = 10\n'.ljust(65536, b'\n')
        (self.repo / 'candidate.py').write_bytes(source)
        self.git('add', '.gitattributes', 'candidate.py')
        self.git('commit', '-qm', 'Freeze CRLF checkout policy')
        self.manifest['protected_paths'].append('.gitattributes')
        self.ready()

        before = self.store.root / 'trials' / 'baseline' / 'screen-1' / 'worktree' / 'candidate.py'
        self.assertEqual(before.read_bytes(), source.replace(b'\n', b'\r\n'))
        result = self.loop.run(execute=True)
        attempt = result['attempts'][0]
        self.assertEqual(attempt['status'], 'kept', attempt)
        evidence = self.store.root / attempt['evidence']
        self.assertEqual(r.read_json(evidence / 'author-input.json')['files'][0]['content'].encode(), source)
        replacement = r.read_json(evidence / 'plan.json')['edits'][0]['content'].encode()
        blob = subprocess.check_output(['git', '-C', str(self.repo), 'show', attempt['candidate_commit'] + ':candidate.py'])
        self.assertEqual(blob, replacement)
        self.assertEqual(blob, b'SCORE = 9.0\n')
        self.assertEqual(len(self.server.calls), 1)

    def test_git_staging_must_preserve_the_validated_replacement_bytes(self):
        self.git('config', 'core.autocrlf', 'false')
        self.git('config', 'core.eol', 'lf')
        (self.repo / '.gitattributes').write_text('candidate.py text\n')
        self.git('add', '.gitattributes')
        self.git('commit', '-qm', 'Freeze Git text normalization')
        self.manifest['protected_paths'].append('.gitattributes')
        self.ready()
        before = self.store.state_path.read_bytes()

        self.server.line_ending = '\r\n'
        result = self.loop.run(execute=True)
        attempt = result['attempts'][0]
        self.assertEqual(attempt['status'], 'author_failed')
        self.assertEqual(attempt['failure_code'], 'candidate_rejected')
        self.assertNotIn('candidate_commit', attempt)
        self.assertEqual(self.store.state_path.read_bytes(), before)
        evidence = self.store.root / attempt['evidence']
        self.assertEqual(r.read_json(evidence / 'plan.json')['edits'][0]['content'], 'SCORE = 9.0\r\n')
        self.assertEqual(r.git(evidence / 'candidate', 'rev-parse', 'HEAD'), self.store.load()['manifest']['baseline'])

        self.server.line_ending = '\n'
        result = self.loop.run(execute=True)
        kept = result['attempts'][1]
        self.assertEqual(kept['status'], 'kept')
        blob = subprocess.check_output(['git', '-C', str(self.repo), 'show', kept['candidate_commit'] + ':candidate.py'])
        self.assertEqual(blob, b'SCORE = 9.0\n')
        self.assertEqual(len(self.server.calls), 2)

    def test_two_model_rounds_create_real_commits_and_learn_from_new_best(self):
        self.ready()
        result = self.native('auto-run', '--execute', '--limit', '2')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        report = json.loads(result.stdout)
        self.assertEqual([item['status'] for item in report['attempts']], ['kept', 'kept'])
        self.assertEqual(len(self.server.calls), 2)
        self.assertEqual(self.git('rev-parse', 'HEAD'), self.head)
        self.assertEqual((self.repo / 'candidate.py').read_text(), 'SCORE = 10\n')
        second = json.loads(self.server.calls[1]['messages'][1]['content'])['untrusted_authoring_input']
        self.assertEqual(second['files'][0]['content'], 'SCORE = 9.0\n')
        self.assertEqual(second['schema_version'], 2)
        self.assertEqual([item['status'] for item in second['feedback']], ['kept'])
        self.assertEqual(report['reserved_output_tokens'], 512)
        self.assertEqual(len(self.store.load()['trials']), 3)
        self.assertNotEqual(report['attempts'][0]['candidate_commit'], report['attempts'][1]['candidate_commit'])

    def test_completion_budget_persists_across_invocations(self):
        self.config['max_output_tokens'] = 256
        self.ready()
        self.assertEqual(self.native('auto-run', '--execute', '--limit', '5').returncode, 0)
        result = self.native('auto-run', '--execute', '--limit', '5')
        self.assertEqual(result.returncode, 0)
        self.assertEqual(json.loads(result.stdout)['stop_reason'], 'auto_budget_exhausted')
        self.assertEqual(len(self.server.calls), 1)

    def test_run_reports_persisted_recovery_and_honors_stop_precedence(self):
        self.config.update(max_attempts=1, max_output_tokens=256)
        self.ready()
        state = self.loop.load()
        _, context = self.loop.view()
        reservation = self.loop.reservation(state['config'], context)
        state['attempts'] = [{'id': 'auto-' + state['loop_id'] + '-1', 'status': 'running',
                              'stage': 'prepare', 'charged_seconds': reservation, 'reserved_output_tokens': 256}]
        state.update(charged_seconds=reservation, reserved_output_tokens=256)
        self.loop.save(state)
        ledgers = (self.loop.state_path, self.store.state_path, self.bridge.identity_path)
        before = [path.read_bytes() for path in ledgers]

        for reason, run_exit in [('needs_recovery', 1), ('stopped', 0)]:
            with self.subTest(reason=reason):
                if reason == 'stopped':
                    self.store.stop()
                report = self.native('auto-report')
                self.assertEqual(report.returncode, 0, report.stderr)
                self.assertEqual(json.loads(report.stdout)['next_action'], reason)
                preflight = self.native('auto-preflight')
                self.assertEqual(preflight.returncode, 1, preflight.stderr)
                self.assertEqual(json.loads(preflight.stdout)['reason'], reason)
                run = self.native('auto-run', '--execute')
                self.assertEqual(run.returncode, run_exit, run.stderr + run.stdout)
                self.assertEqual(json.loads(run.stdout)['stop_reason'], reason)
                self.assertEqual([path.read_bytes() for path in ledgers], before)

        with self.loop.lock_store.lock():
            busy = self.native('auto-run', '--execute')
            self.assertEqual(busy.returncode, 2, busy.stderr + busy.stdout)
            self.assertEqual(busy.stdout, '')
        self.assertEqual([path.read_bytes() for path in ledgers], before)
        recovered = self.native('auto-recover')
        self.assertEqual(recovered.returncode, 0, recovered.stderr)
        summary = json.loads(recovered.stdout)
        self.assertEqual(summary['attempts'][0]['status'], 'interrupted')
        self.assertEqual(summary['charged_seconds'], reservation)
        self.assertEqual(summary['reserved_output_tokens'], 256)
        self.assertEqual(self.server.calls, [])

    def test_oversize_proposal_fails_before_candidate_commit(self):
        self.ready()
        self.server.mode = 'oversize_proposal'
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 1, result.stderr + result.stdout)
        attempt = self.loop.load()['attempts'][0]
        self.assertEqual(attempt['stage'], 'validate_plan')
        self.assertEqual(attempt['failure_code'], 'plan_rejected')
        self.assertNotIn('candidate_commit', attempt)
        self.assertEqual(len(self.store.load()['trials']), 1)
        self.assertEqual(len(self.server.calls), 1)

    def test_blank_model_hypothesis_is_rejected_during_native_decode(self):
        self.ready()
        self.server.hypothesis = '\x1c\x1d\x1e\x1f'
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 1, result.stderr + result.stdout)
        attempt = self.loop.load()['attempts'][0]
        self.assertEqual(attempt['failure_code'], 'plan_rejected')
        evidence = self.store.root / attempt['evidence']
        self.assertTrue((evidence / 'http-response.json').is_file())
        self.assertFalse((evidence / 'plan.json').exists())
        self.assertEqual(len(self.store.load()['trials']), 1)
        self.assertEqual(len(self.server.calls), 1)

    def test_saved_proposal_at_byte_limit_validates_and_replays(self):
        self.ready()
        _, context = self.loop.view()
        state = self.loop.load()
        request_id = 'auto-' + state['loop_id'] + '-1'
        proposal = self.bound('0' * len(context['best']['commit']), request_id, context)
        prefix = 'Synthetic replay fixture '
        proposal['hypothesis'] = prefix
        controls, padding = divmod(b.MAX_PROPOSAL - len(r.canonical(proposal)), 6)
        self.server.hypothesis = prefix + '\x01' * controls + 'x' * padding
        context_file = self.base / 'before.json'
        r.atomic_json(context_file, context)

        run = self.native('auto-run', '--execute')
        self.assertEqual(run.returncode, 0, run.stderr + run.stdout)
        attempt = self.loop.load()['attempts'][0]
        self.assertEqual(attempt['status'], 'kept')
        evidence = self.store.root / attempt['evidence'] / 'proposal.json'
        payload = evidence.read_bytes()
        self.assertEqual(len(payload), b.MAX_PROPOSAL + 1)
        self.assertTrue(payload.endswith(b'\n'))

        validation = [os.environ['JSH_RESEARCH_BINARY'], 'research', 'validate-proposal', str(context_file)]
        validate = subprocess.run([*validation, str(evidence)], cwd=self.base,
                                  capture_output=True, text=True, timeout=30)
        self.assertEqual(validate.returncode, 0, validate.stderr + validate.stdout)
        self.assertEqual(json.loads(validate.stdout), json.loads(payload))

        before = [path.read_bytes() for path in (self.store.state_path, self.loop.state_path)]
        replay = self.native('submit', str(evidence))
        self.assertEqual(replay.returncode, 0, replay.stderr + replay.stdout)
        self.assertEqual(json.loads(replay.stdout)['id'], attempt['trial_id'])
        for suffix in (b' ', b'\n\n'):
            invalid = self.base / 'outside-limit.json'
            invalid.write_bytes(payload[:-1] + suffix)
            self.assertEqual(self.native('submit', str(invalid)).returncode, 2)
            reject = subprocess.run([*validation, str(invalid)], cwd=self.base,
                                    capture_output=True, text=True, timeout=30)
            self.assertEqual(reject.returncode, 2)
        self.assertEqual([path.read_bytes() for path in (self.store.state_path, self.loop.state_path)], before)
        self.assertEqual(len(self.server.calls), 1)

    def test_invalid_output_hits_persistent_failure_ceiling_without_commits(self):
        self.server.mode = 'invalid'
        self.ready()
        result = self.native('auto-run', '--execute', '--limit', '5')
        self.assertEqual(result.returncode, 1, result.stderr + result.stdout)
        self.assertEqual(len(self.server.calls), 2)
        self.assertEqual(len(self.store.load()['trials']), 1)
        self.assertEqual(self.loop.load()['reserved_output_tokens'], 512)
        self.native('auto-run', '--execute', '--limit', '5')
        self.assertEqual(len(self.server.calls), 2)

    def test_redirect_timeout_oversize_noop_and_truncation_fail_closed(self):
        for mode in ('redirect', 'oversize', 'noop', 'length', 'delay'):
            with self.subTest(mode=mode):
                # Separate campaign/auto identity for each subtest.
                self.store = r.Store(self.base / ('campaign-' + mode))
                self.bridge = b.Bridge(r, self.store.root)
                self.loop = a.AutoLoop(r, b, self.store.root, os.environ['JSH_RESEARCH_BINARY'])
                # The request deadline includes spawning the Python HTTP
                # client. Allow it to reach the handler even on busy hosts.
                self.config['request_timeout_seconds'] = 2 if mode == 'delay' else 5
                self.config['max_failures'] = 1
                self.server.mode = mode
                self.ready()
                calls = len(self.server.calls)
                result = self.native('auto-run', '--execute')
                self.assertEqual(result.returncode, 1, result.stderr + result.stdout)
                self.assertEqual(len(self.server.calls), calls + 1)  # No redirects or retries.
                self.assertEqual(len(self.store.load()['trials']), 1)
                state = self.loop.load()
                self.assertEqual(state['reserved_output_tokens'], 256)
                if mode == 'delay':
                    attempt = state['attempts'][0]
                    self.assertEqual(attempt['stage'], 'model_request')
                    self.assertGreaterEqual(attempt['charged_seconds'], self.config['request_timeout_seconds'])

    def test_stale_response_never_rebinds_or_submits(self):
        self.ready()

        def advance_revision():
            # Make the response stale without interrupting the HTTP request.
            with self.store.lock():
                self.store.save(self.store.load())

        self.server.callback = advance_revision
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 1)
        self.assertEqual(len(self.store.load()['trials']), 1)
        self.assertEqual(self.loop.load()['attempts'][0]['stage'], 'commit_candidate')

    def test_stop_during_model_request_interrupts_without_evaluation(self):
        self.ready()
        self.server.mode = 'delay'
        self.server.callback = self.store.stop
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 130, result.stderr + result.stdout)
        self.assertEqual(self.loop.load()['attempts'][0]['status'], 'interrupted')
        self.assertEqual(len(self.store.load()['trials']), 1)

    def test_generated_code_failure_is_not_mistaken_for_improvement(self):
        self.ready()
        self.server.mode = 'fail_eval'
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 1, result.stderr + result.stdout)
        self.assertEqual(self.loop.load()['attempts'][0]['status'], 'failed')
        self.assertEqual(self.store.load()['best_id'], 'baseline')

    def test_key_is_sent_only_in_header_and_never_archived(self):
        self.ready()
        secret = 'test-only-secret-DO-NOT-PERSIST-98371'
        with patch.dict(os.environ, {'JSH_RESEARCH_API_KEY': secret, 'HTTP_PROXY': 'http://192.0.2.1:1'}):
            result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        self.assertEqual(self.server.auth, ['Bearer ' + secret])
        for path in self.loop.directory.rglob('*.json'):
            self.assertNotIn(secret, path.read_text(), str(path))
        self.assertNotIn(secret, result.stdout + result.stderr)

    def test_json_object_fallback_still_uses_strict_native_validation(self):
        self.config['response_format'] = 'json_object'
        self.ready()
        self.assertEqual(self.native('auto-run', '--execute').returncode, 0)
        self.assertEqual(self.server.calls[0]['response_format'], {'type': 'json_object'})
        self.assertIn('required_response_schema', self.server.calls[0]['messages'][-1]['content'])

    def test_resume_after_completed_attempt_does_not_replay_http(self):
        self.ready()
        self.assertEqual(self.native('auto-run', '--execute').returncode, 0)
        state = self.loop.load()
        state['attempts'][0]['status'] = 'running'
        self.loop.save(state)
        recovered = self.loop.recover()
        self.assertEqual(recovered['attempts'][0]['status'], 'kept')
        self.assertEqual(len(self.server.calls), 1)


if __name__ == '__main__':
    unittest.main()
