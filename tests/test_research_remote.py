"""Real HTTP fault injection against a simulated DLC gateway, no GPUs used."""
import base64
from contextlib import redirect_stdout
import copy
import hashlib
import hmac
import importlib.util
import io
import json
import os
from pathlib import Path
import socket
import sys
import threading
import time
import unittest
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from unittest.mock import Mock, patch

from test_research import Fixture, r
from test_research_bridge import b

SCRIPT = Path(__file__).resolve().parents[1] / 'scripts' / 'jsh_research_remote.py'
spec = importlib.util.spec_from_file_location('remote', SCRIPT)
m = importlib.util.module_from_spec(spec)
spec.loader.exec_module(m)
KEY = 'mock-gateway-secret-key-not-for-production'


class MockDLC(BaseHTTPRequestHandler):
    def log_message(self, *_args):
        pass

    def do_POST(self):
        s = self.server
        if self.headers.get('Authorization') != 'Bearer mock-token':
            self.send_error(401)
            return
        message = json.loads(self.rfile.read(int(self.headers['Content-Length'])))
        req, op = message['request'], message['operation']
        digest = r.digest(req)
        s.calls.append(op)
        before_reply = getattr(s, 'before_reply', None)
        if before_reply is not None:
            before_reply()
        if op == 'submit' and digest not in s.jobs:
            s.jobs[digest] = {'job_id': 'dlc-mock-' + str(len(s.jobs)), 'status': 'running'}
        job = s.jobs.get(digest)
        if not job:
            self.send_error(404)
            return
        if op == 'cancel' and s.mode != 'cancel_pending':
            job['status'] = 'cancelled'
        if s.mode == 'drop':
            self.connection.shutdown(socket.SHUT_RDWR)
            self.connection.close()
            return
        job_id = next(iter(s.jobs.values()))['job_id'] if s.mode == 'aliased_job' else job['job_id']
        result = None
        if job['status'] == 'succeeded':
            metrics = {'loss': getattr(s, 'loss_metric', 8), 'violations': 0}
            metrics.update(getattr(s, 'extra_metrics', {}))
            result = {'request_digest': digest, 'job_id': job_id, 'finished_at': int(time.time()),
                      'metrics': metrics, 'metrics_sha256': r.digest({'valid': True, 'metrics': metrics})}
        body = {'protocol': m.PROTOCOL, 'nonce': message['nonce'], 'request_digest': digest,
                'job_id': job_id, 'status': job['status'], 'result': result}
        if s.mode == 'stale':
            body['nonce'] = 'old-nonce'
        if s.mode == 'foreign':
            body['request_digest'] = 'b' * 64
        if s.mode == 'different_job':
            body['job_id'] = 'dlc-foreign'
        if s.mode == 'bad_metrics':
            body['result']['metrics']['violations'] = 1
            body['result']['metrics_sha256'] = r.digest({'valid': True, 'metrics': body['result']['metrics']})
        if s.mode == 'bad_digest':
            body['result']['metrics_sha256'] = '0' * 64
        if s.mode == 'foreign_result':
            body['result']['request_digest'] = 'b' * 64
        raw = r.canonical(body)
        if s.mode == 'duplicate':
            raw = b'{"protocol":"duplicate",' + raw[1:]
        if s.mode == 'nested_result' and result is not None:
            nested = b'[' * 1200 + b'8' + b']' * 1200
            raw = raw.replace(b'"loss":8', b'"loss":' + nested)
        encoding = getattr(s, 'response_encoding', None)
        if encoding:
            raw = raw.decode('ascii').encode(encoding)
        if s.mode == 'double_bom':
            raw = b'\xef\xbb\xbf' * 2 + raw
        signature = hmac.new(KEY.encode(), raw, hashlib.sha256).hexdigest()
        if s.mode == 'forged':
            signature = '0' * 64
        framing = getattr(s, 'response_framing', 'content-length')
        if framing == 'chunked':
            self.protocol_version = 'HTTP/1.1'
        self.send_response(200)
        self.send_header('X-Jsh-Signature', signature)
        if framing == 'chunked':
            self.send_header('Transfer-Encoding', 'chunked')
            self.send_header('Connection', 'close')
            raw = f'{len(raw):x}\r\n'.encode('ascii') + raw + b'\r\n0\r\n\r\n'
        elif framing != 'close-delimited':
            self.send_header('Content-Length', str(len(raw) + getattr(s, 'declared_length_extra', 0)))
        self.end_headers()
        self.wfile.write(raw)


class RemoteTests(Fixture):
    def setUp(self):
        super().setUp()
        self.init()
        self.trial = self.store.load()['trials'][0]['id']
        self.server = ThreadingHTTPServer(('127.0.0.1', 0), MockDLC)
        self.server.jobs, self.server.calls, self.server.mode = {}, [], ''
        thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        thread.start()
        def close():
            self.server.shutdown()
            self.server.server_close()
            thread.join()
        self.addCleanup(close)
        env = patch.dict(os.environ, MOCK_TOKEN='mock-token', MOCK_KEY=KEY)
        env.start()
        self.addCleanup(env.stop)
        self.config = {'endpoint': f'http://127.0.0.1:{self.server.server_port}',
                       'workspace': 'ws-mock', 'resource_pool': 'pool-mock',
                       'image_digest': 'mock/image@sha256:' + 'c' * 64, 'gpus': 8,
                       'lease_seconds': 60, 'max_gpu_seconds': 960, 'max_jobs': 2,
                       'token_env': 'MOCK_TOKEN', 'signing_key_env': 'MOCK_KEY'}
        self.remote = m.Remote(r, b, self.store.root)
        self.remote.initialize(self.config, allow_loopback=True)

    def submit(self, task='task-1', seed=1):
        return self.remote.submit(task, self.trial, 'screen', seed)

    def succeed(self):
        for job in self.server.jobs.values():
            job['status'] = 'succeeded'

    def test_submit_status_result_and_local_state_unchanged(self):
        original = self.store.load()
        self.assertEqual(self.submit()['status'], 'running')
        self.assertEqual(self.remote.operate('status', 'task-1')['status'], 'running')
        self.succeed()
        result = self.remote.operate('result', 'task-1')
        self.assertEqual(result['status'], 'succeeded')
        self.assertEqual(result['result']['metrics']['loss'], 8)
        self.assertEqual(self.store.load(), original)
        self.assertNotIn(KEY, self.remote.path.read_text())
        self.assertNotIn('mock-token', self.remote.path.read_text())
        terminal = self.remote.path.read_bytes()
        self.store.stop()
        self.assertEqual(self.remote.operate('recover', 'task-1'), result)
        self.assertEqual(self.remote.path.read_bytes(), terminal)
        self.assertEqual(self.server.calls, ['submit', 'status', 'result'])

    def test_incomplete_content_length_preserves_last_verified_observation(self):
        local_before = self.store.state_path.read_bytes()
        self.submit()
        for framing in ('close-delimited', 'chunked'):
            self.server.response_framing = framing
            previous = self.remote.operate('status', 'task-1')
            self.assertEqual(previous['status'], 'running', framing)
            self.assertNotIn('last_error', previous, framing)

        self.succeed()
        self.server.response_framing = 'content-length'
        self.server.declared_length_extra = 1
        rejected = self.remote.operate('result', 'task-1')
        self.assertEqual(rejected['status'], 'running')
        self.assertTrue(rejected['last_error'].startswith('unverified_response;'))
        self.assertEqual({key: value for key, value in rejected.items() if key != 'last_error'}, previous)
        ledger, _ = self.remote.load()
        self.assertEqual(ledger['jobs'], {'task-1': rejected})
        self.assertEqual(ledger['charged_gpu_seconds'], 480)

        self.server.declared_length_extra = 0
        recovered = self.remote.operate('recover', 'task-1')
        self.assertEqual(recovered['status'], 'succeeded')
        self.assertNotIn('last_error', recovered)
        self.assertEqual(recovered['request_digest'], previous['request_digest'])
        self.assertEqual(recovered['job_id'], previous['job_id'])
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
        self.assertEqual(self.store.state_path.read_bytes(), local_before)
        self.assertEqual(self.server.calls, ['submit', 'status', 'status', 'result', 'recover'])

    def test_remote_metrics_require_unicode_scalar_names(self):
        local_before = self.store.state_path.read_bytes()
        previous = self.submit()
        self.succeed()
        for label in ('\ud800', '\udfff'):
            with self.subTest(label=repr(label)):
                self.server.extra_metrics = {label: 7}
                rejected = self.remote.operate('result', 'task-1')
                self.assertTrue(rejected['last_error'].startswith('unverified_response;'))
                self.assertEqual({key: value for key, value in rejected.items() if key != 'last_error'}, previous)
                ledger, _ = self.remote.load()
                self.assertEqual(ledger['jobs']['task-1'], rejected)
                self.assertEqual(ledger['charged_gpu_seconds'], 480)
                self.assertEqual(self.submit(), rejected)

        self.server.extra_metrics = {'\U0001f642': 7}
        recovered = self.remote.operate('recover', 'task-1')
        self.assertEqual(recovered['status'], 'succeeded')
        self.assertEqual(recovered['result']['metrics']['\U0001f642'], 7)
        self.assertIn(br'\ud83d\ude42', base64.b64decode(recovered['attestation']['body_base64']))
        self.assertEqual(recovered['request_digest'], previous['request_digest'])
        self.assertEqual(recovered['job_id'], previous['job_id'])
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
        self.assertEqual(self.store.state_path.read_bytes(), local_before)
        self.assertEqual(self.server.calls, ['submit', 'result', 'result', 'recover'])

    def test_utf8_bom_success_retains_exact_signed_attestation(self):
        self.submit()
        self.succeed()
        self.server.response_encoding = 'utf-8-sig'
        result = self.remote.operate('result', 'task-1')
        self.assertEqual(result['status'], 'succeeded')
        attestation = self.remote.load()[0]['jobs']['task-1']['attestation']
        raw = base64.b64decode(attestation['body_base64'])
        parsed = json.loads(raw.decode('utf-8-sig'))
        self.assertEqual(raw, b'\xef\xbb\xbf' + r.canonical(parsed))
        self.assertEqual(parsed['result'], result['result'])
        self.assertEqual(attestation['signature'], hmac.new(KEY.encode(), raw, hashlib.sha256).hexdigest())

    def test_invalid_signed_encodings_do_not_replace_the_last_observation(self):
        before = self.store.state_path.read_bytes()
        submitted = self.submit()
        self.succeed()
        for encoding, mode in [('utf-16', ''), ('utf-32', ''), (None, 'double_bom'), ('utf-8-sig', 'duplicate')]:
            with self.subTest(encoding=encoding, mode=mode):
                self.server.response_encoding, self.server.mode = encoding, mode
                failed = self.remote.operate('result', 'task-1')
                self.assertEqual(failed['status'], 'running')
                self.assertIn('last_error', failed)
                self.assertEqual({key: value for key, value in failed.items() if key != 'last_error'}, submitted)
                self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
                self.assertEqual(self.store.state_path.read_bytes(), before)

    def test_nested_signed_result_keeps_the_job_reconcilable(self):
        before = self.store.state_path.read_bytes()
        submitted = self.submit()
        self.succeed()
        self.server.mode = 'nested_result'
        failed = self.remote.operate('result', 'task-1')
        self.assertEqual(failed['status'], 'running')
        self.assertEqual(failed['last_error'], 'unverified_response; reconcile same identity, reservation retained')
        self.assertEqual({key: value for key, value in failed.items() if key != 'last_error'}, submitted)
        ledger, _ = self.remote.load()
        self.assertEqual(ledger['jobs']['task-1'], failed)
        self.assertEqual(ledger['charged_gpu_seconds'], submitted['reserved_gpu_seconds'])

        self.server.mode = ''
        reconciled = self.remote.operate('result', 'task-1')
        self.assertEqual(reconciled['status'], 'succeeded')
        self.assertEqual(reconciled['job_id'], submitted['job_id'])
        self.assertNotIn('last_error', reconciled)
        self.assertEqual(self.server.calls, ['submit', 'result', 'result'])
        self.assertEqual(self.store.state_path.read_bytes(), before)

    def test_duplicate_submit_no_new_network_or_reservation(self):
        first = self.submit()
        self.assertEqual(first, self.submit())
        self.assertEqual(self.server.calls, ['submit'])
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
        with self.assertRaises(r.ResearchError):
            self.submit(seed=2)

    def test_gateway_credentials_are_required_before_new_reservations(self):
        paths = [self.remote.path, self.store.state_path]
        before = [path.read_bytes() for path in paths]
        cases = {'missing token': (None, KEY), 'missing key': ('mock-token', None),
                 'empty token': ('', KEY), 'short key': ('mock-token', 'short'),
                 'line break': ('mock-token\n', KEY), 'invalid bearer encoding': ('mock-token-\u2603', KEY),
                 'invalid key encoding': ('mock-token', KEY + '\udcff')}
        for case, (token, key) in cases.items():
            with self.subTest(case=case), patch.dict(os.environ):
                for name, value in [('MOCK_TOKEN', token), ('MOCK_KEY', key)]:
                    if value is None:
                        os.environ.pop(name)
                    else:
                        os.environ[name] = value
                with self.assertRaisesRegex(r.ResearchError, '^gateway credentials unavailable$'):
                    self.submit()
                self.assertEqual([path.read_bytes() for path in paths], before)
                self.assertEqual(self.server.calls, [])

        first = self.submit()
        self.assertEqual(first['status'], 'running')
        paid = self.remote.path.read_bytes()
        with patch.dict(os.environ, MOCK_TOKEN='', MOCK_KEY=''):
            self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
            self.assertEqual(self.submit(), first)
        self.assertEqual(self.remote.path.read_bytes(), paid)
        self.assertEqual(self.store.state_path.read_bytes(), before[1])
        self.assertEqual(self.server.calls, ['submit'])

    def test_custom_transport_does_not_require_gateway_credentials(self):
        transport = Mock()
        transport.return_value.call.return_value = {
            'status': 'running', 'job_id': 'custom-job', 'result': None, '_attestation': {},
        }
        remote = m.Remote(r, b, self.store.root, transport=transport)
        with patch.dict(os.environ, MOCK_TOKEN='', MOCK_KEY=''):
            entry = remote.submit('custom', self.trial, 'screen', 1)
        self.assertEqual(entry['job_id'], 'custom-job')
        self.assertEqual(entry['reserved_gpu_seconds'], 480)
        transport.return_value.call.assert_called_once_with('submit', entry['request'])
        self.assertEqual(self.server.calls, [])

    def test_cached_remote_reads_work_while_a_campaign_writer_holds_the_lock(self):
        self.submit()
        self.succeed()
        terminal = self.remote.operate('result', 'task-1')
        self.assertEqual(terminal['status'], 'succeeded')
        running = self.submit('active')
        ledger, _ = self.remote.load()
        paths = [self.remote.path, self.store.state_path, self.remote.bridge.identity_path]
        before = [path.read_bytes() for path in paths]
        calls = list(self.server.calls)

        with self.store.lock():
            for operation in ['status', 'result', 'recover', 'cancel']:
                self.assertEqual(self.remote.operate(operation, 'task-1'), terminal)
            self.assertEqual(self.submit(), terminal)
            self.assertEqual(self.submit('active'), running)

            with self.assertRaisesRegex(r.ResearchError, 'task ID reused'):
                self.submit(seed=2)
            with self.assertRaises(r.CampaignBusy):
                self.submit('new-task')
            with self.assertRaises(r.CampaignBusy):
                self.remote.operate('recover', 'active')

            output = io.StringIO()
            with redirect_stdout(output):
                status = m.main(['--root', str(self.store.root), 'remote-ledger'], r, b)
            self.assertEqual(status, 0)
            self.assertEqual(json.loads(output.getvalue()), ledger)

        self.assertEqual([path.read_bytes() for path in paths], before)
        self.assertEqual(self.server.calls, calls)
        with patch.object(self.remote, 'load', wraps=self.remote.load) as load:
            self.assertEqual(self.submit(), terminal)
            load.assert_called_once()

    def test_response_lost_after_creation_recovers_same_job(self):
        self.server.mode = 'drop'
        result = self.submit()
        self.assertEqual(result['status'], 'submission_unknown')
        self.assertEqual(len(self.server.jobs), 1)
        self.remote = m.Remote(r, b, self.store.root)  # process restart
        self.assertEqual(self.submit(), result)
        self.server.mode = ''
        recovered = self.remote.operate('recover', 'task-1')
        self.assertEqual(recovered['status'], 'running')
        self.assertEqual(self.server.calls, ['submit', 'recover'])
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)

    def test_gateway_job_identity_cannot_bind_two_stage_requests(self):
        local_before = self.store.state_path.read_bytes()
        screen = self.submit('screen-1')
        self.server.jobs[screen['request_digest']]['status'] = 'succeeded'
        screen = self.remote.operate('result', 'screen-1')
        self.assertEqual(screen['status'], 'succeeded')

        self.server.mode = 'aliased_job'
        confirmation = self.remote.submit('confirm-3', self.trial, 'confirm', 3)
        self.assertEqual(confirmation['status'], 'submission_unknown')
        self.assertIsNone(confirmation['job_id'])
        self.assertIn('last_error', confirmation)
        self.assertNotEqual(confirmation['request_digest'], screen['request_digest'])
        self.assertEqual(self.remote.submit('confirm-3', self.trial, 'confirm', 3), confirmation)

        self.server.jobs[confirmation['request_digest']]['status'] = 'succeeded'
        self.assertEqual(self.remote.operate('result', 'confirm-3'), confirmation)
        ledger, _ = self.remote.load()
        self.assertEqual(ledger['jobs'], {'screen-1': screen, 'confirm-3': confirmation})
        self.assertEqual(ledger['charged_gpu_seconds'], 960)

        self.server.mode = ''
        recovered = self.remote.operate('recover', 'confirm-3')
        self.assertEqual(recovered['status'], 'succeeded')
        self.assertNotEqual(recovered['job_id'], screen['job_id'])
        self.assertEqual(recovered['request_digest'], confirmation['request_digest'])
        self.assertEqual(self.remote.operate('result', 'screen-1'), screen)
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 960)
        self.assertEqual(self.server.calls, ['submit', 'result', 'submit', 'result', 'recover'])
        self.assertEqual(self.store.state_path.read_bytes(), local_before)

    def test_connection_failure_before_submit_never_blindly_resubmits(self):
        with patch.object(m.Gateway, 'call', side_effect=ConnectionError):
            self.assertEqual(self.submit()['status'], 'submission_unknown')
        result = self.remote.operate('recover', 'task-1')
        self.assertIn('last_error', result)
        self.assertFalse(self.server.jobs)
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)

    def test_failures_retain_full_reservation(self):
        self.submit()
        next(iter(self.server.jobs.values()))['status'] = 'failed'
        self.assertEqual(self.remote.operate('status', 'task-1')['status'], 'failed')
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
        calls = len(self.server.calls)
        self.remote.operate('recover', 'task-1')
        self.assertEqual(len(self.server.calls), calls)

    def test_budget_exhaustion_does_not_call_gateway(self):
        self.submit()
        self.submit('task-2')
        with self.assertRaises(r.ResearchError):
            self.submit('task-3')
        self.assertEqual(len(self.server.jobs), 2)
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 960)

    def test_forged_stale_foreign_and_rebound_status_rejected(self):
        self.submit()
        for mode in ('forged', 'stale', 'foreign', 'different_job'):
            with self.subTest(mode=mode):
                self.server.mode = mode
                result = self.remote.operate('status', 'task-1')
                self.assertIn('last_error', result)
                self.assertEqual(result['status'], 'running')

    def test_invalid_metrics_and_foreign_result_rejected(self):
        self.submit()
        self.succeed()
        for mode in ('bad_metrics', 'foreign_result', 'bad_digest'):
            self.server.mode = mode
            result = self.remote.operate('result', 'task-1')
            self.assertIn('last_error', result)
            self.assertIsNone(result['result'])

    def test_signed_integer_metric_bounds_preserve_exact_in_range_values(self):
        limit = 10**100
        for task, sign in [('positive', 1), ('negative', -1)]:
            with self.subTest(sign=sign):
                previous = self.submit(task)
                self.server.jobs[previous['request_digest']]['status'] = 'succeeded'
                self.server.loss_metric = sign * (limit + 1)
                rejected = self.remote.operate('result', task)
                self.assertEqual(rejected['status'], 'running')
                self.assertIsNone(rejected['result'])
                self.assertEqual(rejected['attestation'], previous['attestation'])
                self.assertIn('last_error', rejected)

                self.server.loss_metric = sign * limit
                accepted = self.remote.operate('result', task)
                self.assertEqual(accepted['status'], 'succeeded')
                value = accepted['result']['metrics']['loss']
                self.assertIs(type(value), int)
                self.assertEqual(value, sign * limit)
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 960)

    def test_signed_float_metric_preserves_the_existing_binary64_range(self):
        self.submit()
        self.succeed()
        self.server.loss_metric = float('1.00000000000000000001e100')
        accepted = self.remote.operate('result', 'task-1')
        self.assertEqual(accepted['status'], 'succeeded')
        value = accepted['result']['metrics']['loss']
        self.assertIs(type(value), float)
        self.assertEqual(value, 1e100)

    def test_signed_integer_guardrails_compare_exact_values(self):
        limit = 2**53
        self.store = r.Store(self.base / 'exact-guardrails')
        self.manifest['guardrails']['loss'] = {'min': -limit, 'max': limit}
        self.init()
        self.remote = m.Remote(r, b, self.store.root)
        self.remote.initialize(self.config, allow_loopback=True)
        local_before = self.store.state_path.read_bytes()
        for task, sign in [('above-max', 1), ('below-min', -1)]:
            with self.subTest(sign=sign):
                previous = self.submit(task)
                self.server.jobs[previous['request_digest']]['status'] = 'succeeded'
                self.server.loss_metric = sign * (limit + 1)
                rejected = self.remote.operate('result', task)
                self.assertEqual(rejected['status'], 'running')
                self.assertEqual(rejected['attestation'], previous['attestation'])
                self.assertIsNone(rejected['result'])
                self.assertIn('last_error', rejected)

                self.server.loss_metric = sign * limit
                accepted = self.remote.operate('result', task)
                self.assertEqual(accepted['status'], 'succeeded')
                self.assertIs(type(accepted['result']['metrics']['loss']), int)
                self.assertEqual(accepted['result']['metrics']['loss'], sign * limit)
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 960)
        self.assertEqual(self.store.state_path.read_bytes(), local_before)

    def test_expiry_requests_cancellation_and_rejects_late_success(self):
        entry = self.submit()
        self.succeed()
        with patch.object(m.time, 'time', return_value=entry['request']['expires_at'] + 1):
            result = self.remote.operate('result', 'task-1')
        self.assertEqual(result['status'], 'cancelled')
        self.assertTrue(result['cancel_requested'])
        self.assertIsNone(result['result'])
        self.assertEqual(self.server.calls[-1], 'cancel')

    def test_cancel_failure_recovery_keeps_cancel_intent(self):
        self.submit()
        self.server.mode = 'drop'
        result = self.remote.operate('cancel', 'task-1')
        self.assertTrue(result['cancel_requested'])
        self.server.mode = ''
        self.assertEqual(self.remote.operate('recover', 'task-1')['status'], 'cancelled')
        self.assertEqual(self.server.calls[-2:], ['cancel', 'cancel'])

    def test_cancel_requires_a_signed_terminal_acknowledgement(self):
        self.submit()
        previous = self.remote.operate('status', 'task-1')
        self.assertEqual(previous['status'], 'running')
        self.assertNotIn('last_error', previous)
        local_before = self.store.state_path.read_bytes()
        self.server.mode = 'cancel_pending'
        output = io.StringIO()
        with redirect_stdout(output):
            status = m.main(['--root', str(self.store.root), 'remote-cancel', 'task-1'], r, b)
        self.assertEqual(status, 1)
        pending = json.loads(output.getvalue())
        self.assertEqual(pending['status'], 'running')
        self.assertTrue(pending['cancel_requested'])
        self.assertEqual(pending['attestation'], previous['attestation'])
        self.assertIn('last_error', pending)
        ledger, _ = self.remote.load()
        self.assertEqual(ledger['jobs']['task-1'], pending)
        self.assertEqual(ledger['charged_gpu_seconds'], 480)

        self.server.mode = ''
        cancelled = self.remote.operate('recover', 'task-1')
        self.assertEqual(cancelled['status'], 'cancelled')
        self.assertEqual(cancelled['job_id'], previous['job_id'])
        self.assertEqual(cancelled['request_digest'], previous['request_digest'])
        self.assertTrue(cancelled['cancel_requested'])
        self.assertNotIn('last_error', cancelled)
        self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], 480)
        self.assertEqual(self.store.state_path.read_bytes(), local_before)
        self.assertEqual(self.server.calls, ['submit', 'status', 'cancel', 'cancel'])

    def test_stop_blocks_new_submit_and_cancels_existing(self):
        self.submit()
        self.store.stop()
        with self.assertRaises(r.ResearchError):
            self.submit('task-2')
        self.assertEqual(self.remote.operate('recover', 'task-1')['status'], 'cancelled')

    def test_stop_during_remote_io_keeps_cancellation_intent_after_resume(self):
        for task, mode in [('signed-success', ''), ('unverified-success', 'forged')]:
            with self.subTest(mode=mode):
                previous = self.submit(task)
                self.server.jobs[previous['request_digest']]['status'] = 'succeeded'
                before = self.store.state_path.read_bytes()
                self.server.mode = mode
                self.server.before_reply = self.store.stop
                result = self.remote.operate('result', task)
                self.server.mode = ''
                self.server.before_reply = None
                self.assertTrue(self.store.stopped())
                self.assertEqual(self.store.state_path.read_bytes(), before)
                self.remote.bridge.resume()
                self.assertFalse(self.store.stopped())
                self.assertEqual(result['status'], previous['status'])
                self.assertEqual(result['attestation'], previous['attestation'])
                self.assertTrue(result['cancel_requested'])
                self.assertIsNone(result['result'])
                self.assertIn('last_error', result)
                ledger, _ = self.remote.load()
                self.assertEqual(ledger['jobs'][task], result)
                recovered = self.remote.operate('recover', task)
                self.assertEqual(recovered['status'], 'cancelled')
                self.assertEqual(recovered['job_id'], previous['job_id'])
                self.assertTrue(recovered['cancel_requested'])
                self.assertEqual(self.remote.load()[0]['charged_gpu_seconds'], ledger['charged_gpu_seconds'])
        self.assertEqual(self.server.calls, ['submit', 'result', 'cancel'] * 2)

    def test_stop_during_metric_validation_rejects_success_before_admission(self):
        previous = self.submit()
        self.succeed()
        validate_metrics = r.validate_metrics

        def validate_and_stop(*args):
            metrics = validate_metrics(*args)
            self.store.stop()
            return metrics

        with patch.object(r, 'validate_metrics', side_effect=validate_and_stop):
            result = self.remote.operate('result', 'task-1')
        self.assertTrue(result['cancel_requested'])
        self.assertEqual(result['status'], previous['status'])
        self.assertEqual(result['attestation'], previous['attestation'])
        self.assertIsNone(result['result'])
        self.assertNotIn('cancel', self.server.calls)

    def test_terminal_failure_can_be_recorded_if_stop_arrives_during_io(self):
        previous = self.submit()
        self.server.jobs[previous['request_digest']]['status'] = 'failed'
        self.server.before_reply = self.store.stop
        result = self.remote.operate('status', 'task-1')
        self.assertEqual(result['status'], 'failed')
        self.assertTrue(result['cancel_requested'])
        self.assertNotIn('last_error', result)
        self.assertEqual(self.remote.operate('recover', 'task-1'), result)
        self.assertEqual(self.server.calls, ['submit', 'status'])

    def test_config_and_ledger_fail_closed(self):
        with self.assertRaises(r.ResearchError):
            m.validate_config(r, self.config)
        for key, value in [('gpus', True), ('image_digest', 'latest'), ('max_gpu_seconds', 1)]:
            config = dict(self.config, **{key: value})
            with self.assertRaises(r.ResearchError):
                m.validate_config(r, config, True)
        self.submit()
        ledger, _ = self.remote.load()
        ledger['charged_gpu_seconds'] = 0
        r.atomic_json(self.remote.path, ledger)
        with self.assertRaises(r.ResearchError):
            self.remote.load()

    def test_gateway_ports_are_validated_before_initialization(self):
        for port in ('0', '65536', 'not-a-port'):
            with self.subTest(port=port):
                config = {**self.config, 'endpoint': f'http://127.0.0.1:{port}'}
                with self.assertRaisesRegex(r.ResearchError, 'invalid gateway port'):
                    m.validate_config(r, config, allow_loopback=True)
        for endpoint in ('http://127.0.0.1', 'http://127.0.0.1:', 'http://127.0.0.1:65535', 'https://example.invalid'):
            with self.subTest(endpoint=endpoint):
                config = {**self.config, 'endpoint': endpoint}
                self.assertEqual(m.validate_config(r, config, allow_loopback=True)['endpoint'], endpoint)

    def test_legacy_invalid_gateway_port_blocks_only_new_reservations(self):
        self.submit()
        ledger, _ = self.remote.load()
        ledger['config']['endpoint'] = 'http://127.0.0.1:65536'
        ledger['config_digest'] = r.digest(ledger['config'])
        entry = ledger['jobs']['task-1']
        entry['request']['config_digest'] = ledger['config_digest']
        entry['request_digest'] = r.digest(entry['request'])
        entry.update(status='submission_unknown', job_id=None,
                     last_error='unverified_response; reconcile same identity, reservation retained')
        entry.pop('attestation')
        r.atomic_json(self.remote.path, ledger)
        before = self.remote.path.read_bytes()

        self.assertEqual(self.remote.load()[0], ledger)
        self.assertEqual(self.submit(), entry)
        with self.assertRaisesRegex(r.ResearchError, 'invalid gateway port'):
            self.submit('task-2')
        self.assertEqual(self.remote.path.read_bytes(), before)
        self.assertEqual(self.server.calls, ['submit'])

    def test_concurrent_writer_cannot_submit(self):
        with self.store.lock():
            with self.assertRaises(r.ResearchError):
                self.submit()
        self.assertFalse(self.server.jobs)

    def test_crash_after_persisted_intent_retains_reservation(self):
        with patch.object(m.Gateway, 'call', side_effect=KeyboardInterrupt):
            with self.assertRaises(KeyboardInterrupt):
                self.submit()
        ledger, _ = self.remote.load()
        self.assertEqual(ledger['charged_gpu_seconds'], 480)
        self.assertEqual(ledger['jobs']['task-1']['status'], 'submission_unknown')
        self.assertFalse(self.server.jobs)

    def test_late_success_is_rejected_without_receipt(self):
        self.submit()
        self.succeed()
        ledger, _ = self.remote.load()
        entry = ledger['jobs']['task-1']
        with patch.object(m.time, 'time', return_value=entry['request']['expires_at'] + 1):
            result = self.remote.exchange(ledger, entry, 'result')
        self.assertIn('last_error', result)
        self.assertTrue(result['cancel_requested'])
        self.assertIsNone(result['result'])

    def test_embedded_entrypoint_matches_source(self):
        import subprocess
        args = [sys.executable, '-I', '-c', SCRIPT.read_text(), '--embedded',
                SCRIPT.with_name('jsh_research.py').read_text(),
                SCRIPT.with_name('jsh_research_bridge.py').read_text(),
                '--root', str(self.store.root), 'remote-ledger']
        if os.environ.get('JSH_RESEARCH_BINARY'):
            args = [os.environ['JSH_RESEARCH_BINARY'], 'research',
                    '--root=' + str(self.store.root), 'remote-ledger']
        result = subprocess.run(args, capture_output=True, text=True, timeout=10)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout)['protocol'], m.PROTOCOL)


if __name__ == '__main__':
    unittest.main()
