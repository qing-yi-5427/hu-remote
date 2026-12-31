"""Run locally with uv run --with paramiko python qa/keep_awake_ssh_loopback.py."""
import argparse
import hashlib
from pathlib import Path
import os,socket,threading,subprocess,tempfile,logging,json
import paramiko
logging.getLogger('paramiko').setLevel(logging.CRITICAL)
class Server(paramiko.ServerInterface):
    def __init__(self, case, events):
        self.case,self.events=case,events
        self.ready=threading.Event()
    def get_allowed_auths(self,user): return 'password'
    def check_auth_password(self,user,password):
        self.events.append('auth')
        return paramiko.AUTH_SUCCESSFUL if user=='fixture' and password=='fixture-password' and self.case in ('active','recover') else paramiko.AUTH_FAILED
    def check_channel_request(self,kind,idx): return paramiko.OPEN_SUCCEEDED if kind=='session' else paramiko.OPEN_FAILED_ADMINISTRATIVELY_PROHIBITED
    def check_channel_exec_request(self,ch,cmd):
        assert b'/usr/bin/caffeinate -di -t 30' in cmd and b'trap release EXIT' in cmd
        self.ready.set()
        return True
def serve(listener,key,case,events,errors):
    try:
        with listener.accept()[0] as conn, paramiko.Transport(conn) as t:
            opts=t.get_security_options()
            opts.kex=('ecdh-sha2-nistp256',)
            t.add_server_key(key)
            server=Server(case,events)
            t.start_server(server=server)
            ch=t.accept(18)
            if case not in ('active','recover'):
                assert ch is None
                return
            assert ch and server.ready.wait(5)
            ch.settimeout(20)
            with ch.makefile('rb') as stream:
                for line in stream:
                    assert line==b'renew\n'
                    events.append('renew')
                    if case=='recover':
                        ch.sendall(b'!')
                        continue
                    ch.sendall(b'.')
                events.append('EOF')
            ch.shutdown_write()
            ch.send_exit_status(0)
            ch.close()
    except BaseException as e: errors.append(repr(e))
def fixture_binary(native):
    build = subprocess.check_output(
        ['cargo','test','--locked','--offline','-p','macdesk-studio','--lib',*(['--no-default-features'] if native else []),'--no-run','--message-format=json'],
        text=True, cwd=Path(__file__).resolve().parents[1],
    )
    return next(item['executable'] for item in map(json.loads,build.splitlines()) if item.get('executable'))

parser = argparse.ArgumentParser(description=__doc__)
parser.add_argument('--peer', action='store_true',
                    help='Exercise native transport routing under the original Mac host identity')
peer = parser.parse_args().peer
binary = fixture_binary(peer)
with tempfile.TemporaryDirectory() as profile, socket.socket() as sock:
    sock.bind(('127.0.0.1',0));sock.listen();sock.settimeout(20)
    first,other=paramiko.ECDSAKey.generate(),paramiko.ECDSAKey.generate()
    for case,key in [('active',first),('authentication',first),('host-key',other),('recover',first)]:
        events,errors=[],[]
        def run_server():
            serve(sock,key,case,events,errors)
            if case=='recover': serve(sock,key,'active',events,errors)
        sock.settimeout(50 if case=='recover' else 20)
        thread=threading.Thread(target=run_server);thread.start()
        env=dict(os.environ,LOCALAPPDATA=profile,PERCH_AWAKE_TEST_PORT=str(sock.getsockname()[1]),PERCH_AWAKE_TEST_OUTCOME=case)
        env.pop('PERCH_AWAKE_TEST_PEER', None)
        if peer:
            env['PERCH_AWAKE_TEST_PEER'] = '1'
        p=subprocess.run([binary,'keep_awake::tests::loopback_ssh_fixture','--exact','--ignored','--nocapture'],env=env,timeout=70)
        thread.join(22)
        print(case,events,errors,flush=True)
        assert p.returncode==0 and not errors and not thread.is_alive()
        if case=='active': assert events[0]=='auth' and events.count('renew')>=2 and events[-1]=='EOF'
        if case=='recover': assert events==['auth','renew','EOF','auth','renew','renew','EOF']
        if case=='authentication': assert events==['auth']
        if case=='host-key': assert not events
        name = 'configured.invalid' if peer else '127.0.0.1'
        storage = Path(profile) / 'PerchDesk/trusted-ssh-hosts'
        identity = hashlib.sha256(f'{name}\n{sock.getsockname()[1]}'.encode()).hexdigest()
        assert list(storage.iterdir()) == [storage / identity]
        assert (storage / identity).read_bytes() == hashlib.sha256(first.asbytes()).digest()
