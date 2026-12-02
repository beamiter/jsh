"""Read-only readiness, typed feedback, plateau policy and recovery reconciliation."""
from contextlib import redirect_stdout
import copy
import io
import json
import os
import unittest
from unittest.mock import patch

from test_research_auto import AutoFixture, a, r


class ObserveTests(AutoFixture):
    def test_report_is_read_only_and_contains_no_source_endpoint_or_model(self):
        self.ready()
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [path.read_bytes() for path in paths]
        report = self.loop.report()
        self.assertEqual(report['next_action'], 'needs_proposal')
        self.assertTrue(report['can_run'])
        self.assertEqual(report['remaining']['attempts'], 5)
        self.assertEqual(report['counts']['kept'], 0)
        self.assertEqual(report['recent_attempts'], [])
        encoded = json.dumps(report)
        for private in (self.config['endpoint'], self.config['model'], 'SCORE =', 'api_key_env'):
            self.assertNotIn(private, encoded)
        self.assertEqual([path.read_bytes() for path in paths], before)
        self.assertEqual(self.server.calls, [])

    def test_report_does_not_block_on_evaluator_or_loop_writer(self):
        self.ready()
        with self.store.lock(), self.loop.lock_store.lock():
            self.assertEqual(self.loop.report()['next_action'], 'needs_proposal')

    def test_inspection_never_recreates_a_missing_campaign_identity(self):
        self.ready()
        self.bridge.identity_path.unlink()
        with self.assertRaises((r.ResearchError, OSError)):
            self.loop.report()
        self.assertFalse(self.bridge.identity_path.exists())
        self.assertEqual(self.server.calls, [])

    def test_report_recent_bounds_are_enforced(self):
        self.ready()
        for recent in (0, 65, True, 1.0, '1'):
            with self.subTest(recent=recent), self.assertRaises(r.ResearchError):
                self.loop.report(recent)

    def test_report_explains_exhausted_campaign_time_before_trial_limit(self):
        self.ready()
        with self.store.lock():
            campaign = self.store.load()
            charge = campaign['manifest']['budget']['max_seconds'] - 1
            campaign['trials'][0]['charged_seconds'] = campaign['charged_seconds'] = charge
            self.store.save(campaign)
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [path.read_bytes() for path in paths]

        report = self.loop.report()

        self.assertEqual(report['next_action'], 'budget_exhausted')
        self.assertFalse(report['can_run'])
        self.assertGreater(report['remaining']['campaign_trials'], 0)
        self.assertEqual(report['remaining']['campaign_seconds'], 1)
        self.assertEqual(report['next_trial_reservation_seconds'], 20)
        self.assertEqual([path.read_bytes() for path in paths], before)
        self.assertEqual(self.server.calls, [])

    def test_campaign_capacity_advisory_keeps_bridge_and_ledgers_unchanged(self):
        self.ready()
        state = self.loop.load()
        campaign, context = self.loop.view()
        proposal = self.loop.bound_proposal(context, self.loop.next_request_id(state), 'x')
        proposal['commit'] = self.candidate()
        trial = self.bridge.queued_trial(campaign, proposal, r.digest(proposal))
        projected = {**campaign, 'trials': [*campaign['trials'], trial]}
        limit = len(self.store.next_state_bytes(projected)) + r.QUEUED_STATE_HEADROOM
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [path.read_bytes() for path in paths]
        blocked = 'state_capacity_exhausted'

        with patch.object(r, 'MAX_STATE', limit - 1), \
             patch.object(a.AutoLoop, 'sources', side_effect=AssertionError('must not read source')):
            self.assertEqual(self.bridge.snapshot(), context)
            report = self.loop.report()
            self.assertEqual(report['next_action'], blocked)
            self.assertFalse(report['can_run'])
            self.assertEqual(self.loop.preflight()['reason'], blocked)
            output = io.StringIO()
            with redirect_stdout(output):
                status = a.main(['--root', str(self.store.root), 'auto-run', '--execute'], r, self.loop.b, None)
            self.assertEqual(status, 1)
            result = json.loads(output.getvalue())
            self.assertEqual(result['stop_reason'], blocked)
            self.assertEqual(result['attempts'], [])
            self.assertEqual(result['charged_seconds'], 0)
            self.assertEqual(result['reserved_output_tokens'], 0)
            with self.assertRaises(r.StateCapacityExhausted):
                self.bridge.submit(proposal)
            self.assertEqual([path.read_bytes() for path in paths], before)
            self.assertFalse(self.loop.attempt_directory(1).exists())

        with patch.object(r, 'MAX_STATE', limit):
            self.assertEqual(self.loop.report()['next_action'], 'needs_proposal')
            admitted = self.bridge.submit(proposal)
        after = self.store.state_path.read_bytes()
        with patch.object(r, 'MAX_STATE', len(after)):
            self.assertEqual(self.bridge.submit(proposal), admitted)
        self.assertEqual(self.store.state_path.read_bytes(), after)
        self.assertEqual(self.server.calls, [])

    def test_comparison_records_only_known_threshold_outcomes(self):
        self.ready()
        self.store.enqueue(self.proposal(self.candidate('SCORE = 9\n'), 'kept'))
        kept = r.step(self.store)
        self.store.enqueue(self.proposal(self.candidate('SCORE = 8\nCONFIRM = 12\n'), 'archived'))
        archived = r.step(self.store)
        self.store.enqueue(self.proposal(self.candidate('SCORE = 7\n'), 'interrupted'))
        with patch.object(r, 'improves', side_effect=KeyboardInterrupt), self.assertRaises(r.Stopped):
            r.step(self.store)

        campaign = self.store.load()
        interrupted = campaign['trials'][-1]
        trials = {trial['id']: trial for trial in campaign['trials']}
        for status, trial, expected in [('kept', kept, {'screen': True, 'confirm': True}),
                                        ('archived', archived, {'screen': True, 'confirm': False}),
                                        ('interrupted', interrupted, {'screen': None})]:
            with self.subTest(status=status):
                self.assertEqual(trial['status'], status)
                comparison = self.loop.comparison(trial, trials, campaign['manifest'])
                self.assertEqual({stage: data['recorded_meets_min_delta'] for stage, data in comparison['stages'].items()},
                                 expected)

    def test_stopped_preflight_does_not_read_sources_or_run_native_helpers(self):
        self.ready()
        self.store.stop()
        with patch.object(self.loop, 'sources', side_effect=AssertionError('must not read')), \
             patch.object(self.loop, 'native', side_effect=AssertionError('must not spawn')):
            result = self.loop.preflight()
        self.assertFalse(result['ready'])
        self.assertEqual(result['reason'], 'stopped')
        self.assertEqual(self.server.calls, [])

    def test_preflight_rechecks_context_after_native_validation(self):
        self.ready()

        def stop_and_resume(*args):
            self.store.stop()
            self.bridge.resume()

        with patch.object(self.loop, 'native', side_effect=stop_and_resume):
            result = self.loop.preflight()
        self.assertFalse(result['ready'])
        self.assertEqual(result['reason'], 'freshness_check_failed')
        self.assertEqual(self.loop.load()['reserved_output_tokens'], 0)
        self.assertEqual(self.server.calls, [])

    def test_preflight_rechecks_auto_budget_after_native_validation(self):
        self.baseline()
        self.loop.initialize({**self.config, 'max_attempts': 1})
        runner = a.AutoLoop(r, self.loop.b, self.store.root, None)
        campaign_before = self.store.state_path.read_bytes()

        def exhaust_auto_budget(*args):
            with patch.object(runner, 'native', side_effect=r.ResearchError('fixture validation failure')):
                outcome = runner.run(execute=True)
            self.assertEqual(outcome['attempts'][0]['status'], 'author_failed')

        with patch.object(self.loop, 'native', side_effect=exhaust_auto_budget):
            result = self.loop.preflight()

        self.assertFalse(result['ready'])
        self.assertEqual(result['reason'], 'freshness_check_failed')
        self.assertEqual(self.loop.preflight()['reason'], 'auto_budget_exhausted')
        self.assertEqual(self.loop.load()['reserved_output_tokens'], 256)
        self.assertEqual(self.store.state_path.read_bytes(), campaign_before)
        self.assertEqual(self.server.calls, [])

    def test_time_ledger_and_attempt_identity_corruption_fail_closed(self):
        self.ready()
        state = self.loop.load()
        state['charged_seconds'] = 1
        self.loop.save(state)
        with self.assertRaisesRegex(r.ResearchError, 'time charges'):
            self.loop.load()

    def test_legacy_configuration_does_not_acquire_a_plateau_limit(self):
        self.ready()
        state = self.loop.load()
        del state['config']['max_no_improvement']
        state['config_digest'] = r.digest(state['config'])
        self.loop.save(state)
        report = self.loop.report()
        self.assertEqual(report['max_no_improvement'], 0)
        self.assertEqual(report['next_action'], 'needs_proposal')

    def test_patience_is_a_strict_bounded_integer(self):
        self.baseline()
        for patience in (True, -1, 1001, '2', 1.0):
            with self.subTest(patience=patience), self.assertRaises(r.ResearchError):
                self.loop.initialize({**self.config, 'max_no_improvement': patience})
        self.assertEqual(self.server.calls, [])

    def test_only_complete_matching_seed_sets_become_feedback_scores(self):
        self.ready()
        campaign = self.store.load()
        trial = copy.deepcopy(campaign['trials'][0])
        self.assertIsNotNone(self.loop.scores(trial, campaign['manifest'])['screen'])
        trial['results']['screen'].pop()
        self.assertIsNone(self.loop.scores(trial, campaign['manifest'])['screen'])
        trial = copy.deepcopy(campaign['trials'][0])
        trial['results']['screen'][0]['seed'] = 999
        self.assertIsNone(self.loop.scores(trial, campaign['manifest'])['screen'])
        trial = copy.deepcopy(campaign['trials'][0])
        trial['results']['screen'][0]['metrics']['loss'] = True
        with self.assertRaises(r.ResearchError):
            self.loop.scores(trial, campaign['manifest'])

    def test_recovery_rejects_an_active_campaign_writer_before_mutation(self):
        self.ready()
        before = self.loop.state_path.read_bytes()
        with self.store.lock(), self.assertRaises((r.ResearchError, OSError)):
            self.loop.recover()
        self.assertEqual(self.loop.state_path.read_bytes(), before)

    def test_failure_and_nonimprovement_counters_have_different_meanings(self):
        candidate = 'c' * 40
        attempts = [{'id': 'first', 'status': 'screened_out', 'base_commit': 'a', 'candidate_commit': candidate},
                    {'status': 'failed', 'base_commit': 'a'},
                    {'id': 'second', 'status': 'archived', 'base_commit': 'a', 'candidate_commit': candidate}]
        trials = {'first': {'status': 'screened_out', 'commit': candidate},
                  'second': {'status': 'archived', 'commit': candidate}}
        self.assertEqual(self.loop.streaks(attempts, best={'id': 'baseline', 'commit': 'a'}, trials=trials), (0, 2))
        self.assertEqual(self.loop.streaks(attempts, best={'id': 'baseline', 'commit': 'b'}, trials=trials), (0, 0))
        attempts.append({'status': 'kept', 'base_commit': 'a'})
        self.assertEqual(self.loop.streaks(attempts, best={'id': 'baseline', 'commit': 'a'}, trials=trials), (0, 0))


@unittest.skipUnless(os.environ.get('JSH_RESEARCH_BINARY'), 'requires compiled jsh binary')
class ObserveNativeTests(AutoFixture):
    def test_capacity_failure_after_authoring_keeps_attempt_reservation(self):
        self.ready()
        before = self.store.state_path.read_bytes()
        with patch.object(self.loop.bridge, 'submit', side_effect=r.StateCapacityExhausted()):
            result = self.loop.run(limit=3, execute=True)
        self.assertEqual(result['stop_reason'], 'state_capacity_exhausted')
        self.assertEqual(len(result['attempts']), 1)
        self.assertEqual(result['attempts'][0]['status'], 'author_failed')
        self.assertEqual(result['attempts'][0]['failure_code'], 'admission_rejected')
        self.assertEqual(result['reserved_output_tokens'], self.config['max_tokens_per_call'])
        self.assertEqual(result['charged_seconds'], result['attempts'][0]['charged_seconds'])
        self.assertGreater(result['charged_seconds'], 0)
        self.assertEqual(self.store.state_path.read_bytes(), before)
        self.assertEqual(len(self.server.calls), 1)

    def test_failed_trial_at_capacity_keeps_its_terminal_attempt(self):
        self.ready()
        with patch.object(r, 'run_seed', side_effect=r.StateCapacityExhausted()):
            result = self.loop.run(limit=3, execute=True)
        self.assertEqual(result['stop_reason'], 'state_capacity_exhausted')
        self.assertEqual(len(result['attempts']), 1)
        attempt = result['attempts'][0]
        self.assertEqual(attempt['status'], 'failed')
        self.assertEqual(attempt['stage'], 'finished')
        self.assertEqual(result['reserved_output_tokens'], self.config['max_tokens_per_call'])
        self.assertEqual(result['charged_seconds'], attempt['charged_seconds'])
        self.assertGreater(result['charged_seconds'], 0)
        trial = self.store.load()['trials'][-1]
        self.assertEqual(trial['id'], attempt['trial_id'])
        self.assertEqual(trial['reason'], r.STATE_CAPACITY_MESSAGE)
        self.assertEqual(len(self.server.calls), 1)

    def test_preflight_uses_actual_validator_without_network_or_state_writes(self):
        self.ready()
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [path.read_bytes() for path in paths]
        result = self.native('auto-preflight')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        report = json.loads(result.stdout)
        self.assertTrue(report['ready'])
        self.assertEqual(report['reason'], 'ready_offline')
        self.assertFalse(report['network_checked'])
        self.assertFalse(report['execution_authorized'])
        self.assertFalse(report['sandbox_verified'])
        self.assertEqual(report['source_files'], 1)
        self.assertEqual([path.read_bytes() for path in paths], before)
        self.assertEqual(self.server.calls, [])

    def test_advisories_handle_attempt_finishing_after_campaign_read(self):
        self.ready()
        view = self.loop.view
        paths = (self.loop.state_path, self.store.state_path, self.bridge.identity_path)

        def finish_attempt_after_snapshot():
            snapshot = view()
            if not completed:
                run = self.native('auto-run', '--execute')
                self.assertEqual(run.returncode, 0, run.stderr + run.stdout)
                self.assertEqual(json.loads(run.stdout)['attempts'][-1]['status'], 'kept')
                completed.extend(path.read_bytes() for path in paths)
            return snapshot

        for advisory, ready_key, reason_key in (
                (self.loop.preflight, 'ready', 'reason'),
                (self.loop.report, 'can_run', 'next_action')):
            with self.subTest(advisory=advisory.__name__):
                completed = []
                with patch.object(self.loop, 'view', side_effect=finish_attempt_after_snapshot):
                    result = advisory()
                self.assertFalse(result[ready_key])
                self.assertEqual(result[reason_key], 'freshness_check_failed')
                self.assertEqual([path.read_bytes() for path in paths], completed)

        with patch.object(self.loop, 'view', wraps=view) as observed:
            report = self.loop.report()
        observed.assert_called_once_with()
        self.assertEqual(report['counts']['kept'], 2)
        self.assertTrue(self.loop.preflight()['ready'])
        self.assertEqual(len(self.server.calls), 2)

    def test_report_is_bounded_and_reports_measured_best_scores(self):
        self.ready()
        run = self.native('auto-run', '--execute', '--limit', '3')
        self.assertEqual(run.returncode, 0, run.stderr + run.stdout)
        result = self.native('auto-report', '--recent', '1')
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report['counts']['kept'], 3)
        self.assertEqual(report['omitted_attempts'], 2)
        self.assertEqual(len(report['recent_attempts']), 1)
        self.assertEqual(report['recent_attempts'][0]['attempt'], 3)
        self.assertAlmostEqual(report['best']['scores']['confirm'], 7.0000035)
        self.assertEqual(len(self.server.calls), 3)

    def test_report_preserves_historical_threshold_decision(self):
        evaluator = self.repo / 'evaluate.py'
        evaluator.write_text(evaluator.read_text().replace(
            'score + seed / 1000000',
            '(0.03 if seed % 2 else 0.04) if candidate.SCORE == 10 else (0.04 if seed % 2 else 0.05)'))
        self.git('add', 'evaluate.py')
        self.git('commit', '-qm', 'Set decimal objective fixtures')
        self.manifest['objective'].update(direction='max', min_delta=0.01)
        self.ready()

        def legacy_improves(candidate, incumbent, objective):
            metric = objective['metric']
            return r.mean_score(candidate, metric) - r.mean_score(incumbent, metric) > objective['min_delta']

        with patch.object(r, 'improves', side_effect=legacy_improves):
            result = self.loop.run(execute=True)
        self.assertEqual(result['attempts'][0]['status'], 'screened_out')
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [path.read_bytes() for path in paths]

        report = self.loop.report()

        comparison = report['recent_attempts'][0]['comparison']['stages']['screen']
        self.assertTrue(comparison['meets_min_delta'])
        self.assertIs(comparison['recorded_meets_min_delta'], False)
        self.assertEqual(comparison['mean_improvement'], 0.010000000000000002)
        self.assertEqual([path.read_bytes() for path in paths], before)
        self.assertEqual(len(self.server.calls), 1)

    def test_feedback_distinguishes_plan_rejection_from_evaluation(self):
        self.ready()
        self.server.mode = 'invalid'
        self.assertEqual(self.native('auto-run', '--execute').returncode, 1)
        self.server.mode = 'valid'
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        sent = json.loads(self.server.calls[1]['messages'][1]['content'])['untrusted_authoring_input']
        self.assertEqual(sent['schema_version'], 2)
        record = sent['feedback'][0]
        self.assertEqual(record['failure_code'], 'plan_rejected')
        self.assertEqual(record['stage'], 'validate_plan')
        self.assertIsNone(record['trial_id'])
        self.assertEqual(record['scores'], {'screen': None, 'confirm': None})
        self.assertEqual(self.loop.load()['failure_streak'], 0)

    def test_manual_request_id_collision_keeps_early_author_failure_unbound(self):
        self.ready()
        self.server.mode = 'redirect'
        failed = self.loop.run(execute=True)
        attempt = failed['attempts'][0]
        self.assertEqual((attempt['status'], attempt['stage']), ('author_failed', 'model_request'))
        self.assertNotIn('candidate_commit', attempt)
        self.assertNotIn('trial_id', attempt)

        self.store.enqueue(self.proposal(self.candidate('SCORE = 7\n'), attempt['id']))
        manual = r.step(self.store)
        self.assertEqual(manual['status'], 'kept')
        report = self.loop.report()
        self.assertEqual(report['next_action'], 'needs_proposal')
        self.assertEqual(report['best']['id'], manual['id'])
        expected = {'attempt': 1, 'status': 'author_failed', 'stage': 'model_request',
                    'failure_code': 'transport_failed', 'trial_id': None,
                    'scores': {'screen': None, 'confirm': None}}
        self.assertEqual(report['recent_attempts'], [{**expected, 'comparison': None}])
        before = self.loop.state_path.read_bytes()
        recovered = self.loop.recover()
        self.assertEqual(recovered['failure_streak'], 1)
        self.assertEqual(recovered['attempts'], [attempt])
        self.assertEqual(self.loop.state_path.read_bytes(), before)
        self.assertTrue(self.loop.preflight()['ready'])

        self.server.mode = 'valid'
        self.assertEqual(self.loop.run(execute=True)['attempts'][-1]['status'], 'kept')
        self.assertEqual(len(self.server.calls), 2)
        sent = json.loads(self.server.calls[-1]['messages'][1]['content'])['untrusted_authoring_input']
        self.assertEqual(sent['feedback'], [expected])
        self.assertEqual(sent['context']['best']['id'], manual['id'])

    def test_plateau_stops_across_invocations_without_resetting_budget(self):
        self.manifest['objective']['direction'] = 'max'
        self.config['max_no_improvement'] = 2
        self.ready()
        result = self.native('auto-run', '--execute', '--limit', '5')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        self.assertEqual(json.loads(result.stdout)['stop_reason'], 'no_improvement_limit')
        self.assertEqual(len(self.server.calls), 2)
        before = self.loop.state_path.read_bytes()
        self.assertEqual(self.loop.report()['no_improvement_streak'], 2)
        self.assertEqual(self.loop.report()['failure_streak'], 0)
        revision = self.store.load()['revision']
        self.assertEqual(self.native('stop').returncode, 0)
        resumed = self.native('resume')
        self.assertEqual(resumed.returncode, 0, resumed.stderr)
        self.assertEqual(json.loads(resumed.stdout)['revision'], revision + 1)
        again = self.native('auto-run', '--execute', '--limit', '5')
        self.assertEqual(json.loads(again.stdout)['stop_reason'], 'no_improvement_limit')
        self.assertEqual(self.loop.state_path.read_bytes(), before)
        self.assertEqual(len(self.server.calls), 2)
        feedback = json.loads(self.server.calls[1]['messages'][1]['content'])['untrusted_authoring_input']['feedback'][0]
        self.assertEqual(feedback['status'], 'screened_out')
        self.assertIsNone(feedback['scores']['confirm'])

    def test_remeasured_incumbent_reopens_plateau_even_with_same_commit(self):
        evaluator = self.repo / 'evaluate.py'
        evaluator.write_text(evaluator.read_text().replace(
            'score = candidate.SCORE',
            'score = candidate.SCORE + (1 if os.environ["JSH_RESEARCH_TRIAL"] == "e000003" else 0)'))
        self.git('add', 'evaluate.py')
        self.git('commit', '-qm', 'Simulate different trial measurements for the same commit')
        self.manifest['objective']['direction'] = 'max'
        self.config['max_no_improvement'] = 1
        self.ready()
        commit = self.candidate('SCORE = 11\n')
        original = self.store.enqueue(self.proposal(commit, request_id='original'))
        self.assertEqual(r.step(self.store)['status'], 'kept')
        authored = self.native('auto-run', '--execute')
        self.assertEqual(authored.returncode, 0, authored.stderr + authored.stdout)
        self.assertEqual(json.loads(authored.stdout)['attempts'][0]['status'], 'screened_out')
        blocked = self.loop.report()
        self.assertEqual(blocked['next_action'], 'no_improvement_limit')
        self.assertEqual(blocked['no_improvement_streak'], 1)
        self.assertEqual(blocked['best']['id'], original['id'])

        repeat = self.store.enqueue(self.proposal(commit, request_id='remeasurement'))
        self.assertEqual(r.step(self.store)['status'], 'kept')
        ledgers = (self.loop.state_path, self.store.state_path, self.bridge.identity_path)
        before = [path.read_bytes() for path in ledgers]
        report = self.loop.report()

        self.assertTrue(report['can_run'])
        self.assertEqual(report['no_improvement_streak'], 0)
        self.assertEqual(report['best']['id'], repeat['id'])
        self.assertEqual(report['best']['commit'], blocked['best']['commit'])
        self.assertGreater(report['best']['scores']['screen'], blocked['best']['scores']['screen'])
        self.assertEqual(report['recent_attempts'][0]['comparison']['reference']['id'], original['id'])
        self.assertTrue(self.loop.preflight()['ready'])
        self.assertEqual([path.read_bytes() for path in ledgers], before)
        self.assertEqual(len(self.server.calls), 1)

    def test_preflight_report_and_execution_agree_on_token_exhaustion(self):
        self.config['max_output_tokens'] = 383
        self.ready()
        self.assertEqual(self.native('auto-run', '--execute').returncode, 0)
        before = self.loop.state_path.read_bytes()
        result = self.native('auto-report')
        self.assertEqual(result.returncode, 0, result.stderr)
        report = json.loads(result.stdout)
        self.assertEqual(report['next_action'], 'auto_budget_exhausted')
        self.assertEqual(report['remaining']['reserved_output_tokens'], 127)
        self.assertEqual(report['next_attempt_reservation_output_tokens'], 256)
        result = self.native('auto-preflight')
        self.assertEqual(result.returncode, 1)
        self.assertEqual(json.loads(result.stdout)['reason'], 'auto_budget_exhausted')
        result = self.native('auto-run', '--execute')
        self.assertEqual(json.loads(result.stdout)['stop_reason'], 'auto_budget_exhausted')
        self.assertEqual(len(self.server.calls), 1)
        self.assertEqual(self.loop.state_path.read_bytes(), before)

    def test_blocked_run_does_not_repeat_a_past_failure_exit(self):
        self.config['max_output_tokens'] = self.config['max_tokens_per_call']
        self.server.mode = 'invalid'
        self.ready()
        ledgers = (self.loop.state_path, self.store.state_path, self.bridge.identity_path)

        def invoke():
            output = io.StringIO()
            with redirect_stdout(output):
                status = a.main(['--root', str(self.store.root), 'auto-run', '--execute'], r, self.loop.b,
                                self.loop.binary)
            return status, json.loads(output.getvalue())

        first_exit, first = invoke()
        self.assertEqual(first_exit, 1)
        self.assertEqual(first['stop_reason'], 'invocation_limit')
        self.assertEqual(first['attempts'][0]['status'], 'author_failed')
        for command, reason in ((None, 'auto_budget_exhausted'), ('stop', 'stopped'),
                                ('resume', 'auto_budget_exhausted')):
            with self.subTest(command=command):
                if command is not None:
                    self.assertEqual(self.native(command).returncode, 0)
                before = [path.read_bytes() for path in ledgers]
                status, repeated = invoke()
                self.assertEqual(status, 0)
                self.assertEqual(repeated['stop_reason'], reason)
                self.assertEqual(repeated['attempts'], first['attempts'])
                self.assertEqual([path.read_bytes() for path in ledgers], before)
                self.assertEqual(len(self.server.calls), 1)

    def test_interrupt_after_admission_reconciles_after_manual_evaluation(self):
        self.ready()
        with patch.object(self.loop, 'evaluate', side_effect=KeyboardInterrupt):
            interrupted = self.loop.run(execute=True)
        self.assertEqual(interrupted['attempts'][0]['status'], 'interrupted')
        self.assertEqual(self.loop.report()['next_action'], 'evaluate_queued')
        outcome = r.step(self.store)
        self.assertEqual(outcome['status'], 'kept', outcome)
        before = self.loop.load()
        self.assertEqual(self.loop.report()['next_action'], 'needs_reconciliation')
        blocked = self.native('auto-run', '--execute')
        self.assertEqual(json.loads(blocked.stdout)['stop_reason'], 'needs_reconciliation')
        recovered = self.loop.recover()
        self.assertEqual(recovered['attempts'][0]['status'], 'kept')
        self.assertEqual(recovered['failure_streak'], 0)
        self.assertEqual(recovered['charged_seconds'], before['charged_seconds'])
        self.assertEqual(recovered['reserved_output_tokens'], before['reserved_output_tokens'])
        snapshot = self.loop.state_path.read_bytes()
        self.loop.recover()
        self.assertEqual(self.loop.state_path.read_bytes(), snapshot)
        self.assertEqual(len(self.server.calls), 1)

    def test_already_reconciled_interruption_keeps_author_feedback_stage(self):
        self.ready()
        with patch.object(r, 'run_seed', side_effect=KeyboardInterrupt):
            result = self.loop.run(execute=True)
        attempt = result['attempts'][0]
        self.assertEqual(result['stop_reason'], 'interrupted')
        self.assertEqual(attempt['status'], 'interrupted')
        self.assertEqual(attempt['stage'], 'evaluate')
        self.assertEqual(attempt['trial_id'], self.store.load()['trials'][-1]['id'])
        paths = [self.loop.state_path, self.store.state_path, self.bridge.identity_path]
        before = [path.read_bytes() for path in paths]

        self.loop.recover()

        self.assertEqual([path.read_bytes() for path in paths], before)
        self.assertEqual(len(self.server.calls), 1)
        result = self.native('auto-run', '--execute')
        self.assertEqual(result.returncode, 0, result.stderr + result.stdout)
        feedback = json.loads(self.server.calls[1]['messages'][1]['content'])['untrusted_authoring_input']['feedback']
        self.assertEqual(feedback[0], {'attempt': 1, 'status': 'interrupted', 'stage': 'evaluate',
                                       'failure_code': 'interrupted', 'trial_id': attempt['trial_id'],
                                       'scores': {'screen': None, 'confirm': None}})

    def test_recovery_can_bind_durable_candidate_without_saved_trial_id(self):
        self.ready()
        submit = self.loop.bridge.submit

        def interrupt_after_submit(*args, **kwargs):
            submit(*args, **kwargs)
            raise KeyboardInterrupt

        with patch.object(self.loop.bridge, 'submit', side_effect=interrupt_after_submit):
            result = self.loop.run(execute=True)
        attempt = result['attempts'][0]
        self.assertEqual((attempt['status'], attempt['stage']), ('interrupted', 'submit'))
        self.assertNotIn('trial_id', attempt)
        outcome = r.step(self.store)
        self.assertEqual(outcome['commit'], attempt['candidate_commit'])
        self.assertEqual(self.loop.report()['next_action'], 'needs_reconciliation')
        recovered = self.loop.recover()['attempts'][0]
        self.assertEqual((recovered['status'], recovered['trial_id']), ('kept', outcome['id']))
        self.assertTrue(self.loop.preflight()['ready'])
        self.assertEqual(len(self.server.calls), 1)

    def test_terminal_reconciliation_precedes_campaign_queue_and_budget(self):
        self.manifest['budget']['max_trials'] = 3
        self.ready()
        with patch.object(self.loop, 'evaluate', side_effect=KeyboardInterrupt):
            interrupted = self.loop.run(execute=True)
        self.assertEqual(interrupted['attempts'][0]['status'], 'interrupted')
        self.assertEqual(r.step(self.store)['status'], 'kept')
        self.store.enqueue(self.proposal(self.candidate('SCORE = 12\n'), 'manual-next'))

        for campaign_action in ('evaluate_queued', 'budget_exhausted'):
            with self.subTest(campaign_action=campaign_action):
                self.assertEqual(self.bridge.snapshot()['next_action'], campaign_action)
                paths = [self.store.state_path, self.loop.state_path]
                before = [path.read_bytes() for path in paths]
                self.assertEqual(self.loop.report()['next_action'], 'needs_reconciliation')
                self.assertEqual(self.loop.preflight()['reason'], 'needs_reconciliation')
                self.assertEqual(self.loop.run(execute=True)['stop_reason'], 'needs_reconciliation')
                self.assertEqual([path.read_bytes() for path in paths], before)
            if campaign_action == 'evaluate_queued':
                self.assertEqual(r.step(self.store)['status'], 'screened_out')

        recovered = self.loop.recover()
        self.assertEqual(recovered['attempts'][0]['status'], 'kept')
        self.assertEqual(recovered['failure_streak'], 0)
        self.assertEqual(self.loop.report()['next_action'], 'budget_exhausted')
        self.assertEqual(len(self.server.calls), 1)

    def test_recovery_rejects_changed_trial_binding_atomically(self):
        self.ready()
        self.assertEqual(self.native('auto-run', '--execute').returncode, 0)
        state = self.loop.load()
        state['attempts'][0]['status'] = 'running'
        for field, value in [('candidate_commit', 'f' * 40), ('candidate_commit', 42),
                             ('candidate_commit', None), ('trial_id', 'e000999')]:
            with self.subTest(field=field, value=value):
                malformed = copy.deepcopy(state)
                malformed['attempts'][0][field] = value
                self.loop.save(malformed)
                before = self.loop.state_path.read_bytes()
                with self.assertRaises(r.ResearchError):
                    self.loop.report()
                with self.assertRaises(r.ResearchError):
                    self.loop.recover()
                self.assertEqual(self.loop.state_path.read_bytes(), before)
        self.assertEqual(len(self.server.calls), 1)

    def test_report_projects_fixed_fields_instead_of_persisted_error_text(self):
        self.ready()
        self.server.mode = 'invalid'
        self.assertEqual(self.native('auto-run', '--execute').returncode, 1)
        state = self.loop.load()
        state['attempts'][0]['reason'] = 'private-provider-body-12345'
        self.loop.save(state)
        result = self.native('auto-report')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn('private-provider-body', result.stdout)
        self.assertNotIn(self.config['endpoint'], result.stdout)
        self.assertEqual(json.loads(result.stdout)['recent_attempts'][0]['failure_code'], 'plan_rejected')


if __name__ == '__main__':
    unittest.main()
