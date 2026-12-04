#!/usr/bin/env python3
"""Actual standalone jsh CLI crash/restart with a loopback SIMULATED provider.
Only disposable fixture commands run; no real API, credential or project edits.
"""
import argparse
import http.server
import json
import os
from pathlib import Path
import signal
import subprocess
import tempfile
import threading
import time

class Provider:
    def __init__(self, reply=None, stall=False):
        self.requests = []
        self.release = threading.Event()
        fixture = self
        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, *_args): pass
            def do_POST(self):
                fixture.requests.append(json.loads(self.rfile.read(int(self.headers['Content-Length']))))
                if stall:
                    fixture.release.wait(10)
                body = json.dumps({'model':'fixture','message':{'role':'assistant','content':json.dumps(
                    reply or {'action':'done','message':'finished'})}, 'done':True, 'done_reason':'stop'}).encode()
                try:
                    self.send_response(200); self.send_header('Content-Length', str(len(body))); self.end_headers()
                    self.wfile.write(body)
                except (BrokenPipeError, ConnectionResetError): pass
        self.server = http.server.ThreadingHTTPServer(('127.0.0.1',0), Handler)
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True); self.thread.start()
    @property
    def url(self): return 'http://127.0.0.1:' + str(self.server.server_port)
    def close(self):
        self.release.set(); self.server.shutdown(); self.server.server_close(); self.thread.join()

class Process:
    def __init__(self, binary, root, provider, command, cwd=None):
        env = {key:value for key,value in os.environ.items() if not (
            key.endswith('_PROXY') or key.endswith('_proxy') or key.startswith('JSH_AI_') or
            key.startswith('JSH_AGENT_') or key in ('OPENAI_API_KEY','ANTHROPIC_API_KEY'))}
        env.update(HOME=str(root/'home'), XDG_STATE_HOME=str(root/'state'), JSH_AI_PROVIDER='ollama',
            JSH_AI_BASE_URL=provider.url, JSH_AGENT_PROTOCOL='text', NO_PROXY='127.0.0.1,localhost')
        self.process = subprocess.Popen([str(binary), '-c', command], cwd=cwd or root, env=env,
            stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, start_new_session=True)
        self.output = bytearray()
        def read():
            while True:
                value = self.process.stdout.read(1)
                if not value: break
                self.output.extend(value)
        self.reader = threading.Thread(target=read, daemon=True); self.reader.start()
    def send(self, value): self.process.stdin.write(value); self.process.stdin.flush()
    def wait_for(self, text):
        until = time.monotonic()+8
        while text.encode() not in self.output:
            if self.process.poll() is not None or time.monotonic()>until:
                raise AssertionError('prompt missing '+text+': '+self.output.decode(errors='replace'))
            time.sleep(.01)
    def crash(self):
        # Kill only the Agent parent: existing model/command child ownership
        # must independently honor parent death. No cooperative checkpoint.
        self.process.kill(); self.process.wait(3); self.reader.join(3)
    def finish(self, value=b'quit\n'):
        self.send(value); self.process.stdin.close()
        code = self.process.wait(5); self.reader.join(3)
        assert code == 0, self.output.decode(errors='replace')
    def cleanup(self):
        if self.process.poll() is None:
            os.killpg(self.process.pid, signal.SIGKILL); self.process.wait(3)
        self.reader.join(2)

def until(predicate):
    deadline=time.monotonic()+8
    while not predicate():
        assert time.monotonic()<deadline, 'fixture deadline'
        time.sleep(.01)

def main():
    parser=argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--binary',type=Path,required=True)
    parser.add_argument('--report',type=Path,required=True)
    args=parser.parse_args(); binary=args.binary.resolve(strict=True)
    observations=[]
    with tempfile.TemporaryDirectory(prefix='jsh-agent-resume-') as scratch:
        root=Path(scratch); (root/'home').mkdir(mode=0o700); (root/'state').mkdir(mode=0o700)
        provider=Provider(stall=True); processes=[]
        try:
            original=Process(binary,root,provider,'agent --save model inspect fixture'); processes.append(original)
            until(lambda: len(provider.requests)==1)
            concurrent=Process(binary,root,provider,'agent --resume model'); processes.append(concurrent)
            assert concurrent.process.wait(5)!=0, 'concurrent resume stole the active session'
            assert len(provider.requests)==1
            original.crash()
            (root/'other').mkdir()
            foreign=Process(binary,root,provider,'agent --resume model',cwd=root/'other'); processes.append(foreign)
            assert foreign.process.wait(5)!=0, 'resume crossed the starting directory scope'
            assert len(provider.requests)==1
            resumed=Process(binary,root,provider,'agent --resume model'); processes.append(resumed)
            resumed.wait_for('you> ')
            assert len(provider.requests)==1, 'unknown model request replayed'
            resumed.finish()
            observations.append(dict(case='provider-crash',requests=1,replayed=0))
        finally:
            for process in processes: process.cleanup()
            provider.close()
        counter=root/'command-count'
        command=f"printf x >> '{counter}'; sleep 30"
        provider=Provider({'action':'run','command':command}); processes=[]
        try:
            original=Process(binary,root,provider,'agent --save command inspect fixture'); processes.append(original)
            original.wait_for('[y] run')
            assert not counter.exists(), 'approval prompt executed command'
            # Crash while the exact approval is pending; resume must show the
            # same card and must not issue another provider request.
            original.crash()
            resumed=Process(binary,root,provider,'agent --resume command'); processes.append(resumed)
            resumed.wait_for('[y] run')
            assert len(provider.requests)==1 and not counter.exists()
            resumed.send(b'y\nRUN\n')
            until(lambda: counter.exists() and counter.read_text()=='x')
            resumed.crash()
            unknown=Process(binary,root,provider,'agent --resume command'); processes.append(unknown)
            unknown.wait_for('you> ')
            assert len(provider.requests)==1 and counter.read_text()=='x', 'uncertain execution replayed'
            unknown.finish()
            observations.append(dict(case='approval-and-command-crash',requests=1,executions=1,replayed=0))
            duplicate=Process(binary,root,provider,'agent --save command different'); processes.append(duplicate)
            assert duplicate.process.wait(5)!=0, 'existing session overwritten'
            assert len(provider.requests)==1
        finally:
            for process in processes: process.cleanup()
            provider.close()
        # Plain goals keep the original ephemeral entry path; no surprise save.
        before=set((root/'home'/'.jsh'/'agents').iterdir())
        provider=Provider(); processes=[]
        try:
            plain=Process(binary,root,provider,'agent ordinary fixture'); processes.append(plain)
            plain.wait_for('follow-up')
            plain.finish(b'\n')
            assert len(provider.requests)==1
            assert set((root/'home'/'.jsh'/'agents').iterdir())==before
            observations.append(dict(case='ordinary-ephemeral',requests=1,new_checkpoints=0))
        finally:
            for process in processes: process.cleanup()
            provider.close()
    args.report.write_text(json.dumps(dict(passed=True,provider='loopback-simulated',observations=observations),indent=2)+'\n')
    print(json.dumps(observations))

if __name__=='__main__': main()
