#!/usr/bin/env python3
"""Runs the tests that clients of Gotenberg 9 have, as they are, against this server.

usage: tools/sdktest.py [python] [csharp]

  python  https://github.com/stumpylog/gotenberg-client (needs git; its packages go to a virtual environment)
  csharp  https://github.com/ChangemakerStudios/GotenbergSharpApiClient (needs git and the .NET SDK)

Those that talk to a server get ours in place of a container. Tests fail that ask for what MuCraft
leaves out (PDF/A and PDF/UA) and a few more, each with its reason below; any other failure is an
error. The tests of chromiumly and gotenberg-php talk to no server, and gotenberg-go-client is one
for Gotenberg 8. The clients are kept in $MUCRAFT_SDK, else out/sdk. $MUCRAFT names the program
(target/release/mucraft-server).
"""
import functools, http.server, os, re, shutil, socket, subprocess, sys, threading, time, urllib.request, venv

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
KEEP = os.path.abspath(os.environ.get('MUCRAFT_SDK', f'{ROOT}/out/sdk'))
PROGRAM = os.path.abspath(os.environ.get('MUCRAFT', f'{ROOT}/target/release/mucraft-server'))
NO_PDFA = 'PDF/A and PDF/UA are left out'
KNOWN = {
    'python': [
        (r'pdfa|remediate|\[validate\]', NO_PDFA),
        (r'\[metadata\]', 'wants the author of a photo in the file as that of the file'),
    ],
    'csharp': [(r'Remediate|PdfA|RunsRotateMetadataAndEncrypt|RefusesAnInvalidOrder', NO_PDFA)],
}
# In place of pytest-docker, and of a name that only containers know.
PLUGIN = '''
import os, pytest

class Services:
    def port_for(self, name, port):
        return int(os.environ['SDK_SERVER' if port == 3000 else 'SDK_WEB'])
    def wait_until_responsive(self, check, timeout, pause):
        assert check()

@pytest.fixture(scope='session')
def docker_ip():
    return '127.0.0.1'

@pytest.fixture(scope='session')
def docker_services():
    return Services()

@pytest.hookimpl(tryfirst=True)
def pytest_fixture_setup(fixturedef, request):
    if fixturedef.argname == 'webserver_docker_internal_url':
        url = 'http://localhost:' + os.environ['SDK_WEB']
        fixturedef.cached_result = (url, fixturedef.cache_key(request), None)
        return url
'''


def checkout(url, commit):
    d = f'{KEEP}/{url.rsplit("/", 1)[1]}'
    if not os.path.exists(d):
        subprocess.run(['git', 'init', '-q', d], check=True)
    git = ['git', '-C', d]
    if subprocess.run([*git, 'rev-parse', '-q', '--verify', 'HEAD'], capture_output=True, text=True).stdout.strip() != commit:
        subprocess.run([*git, 'fetch', '-q', '--depth', '1', url, commit], check=True)
        subprocess.run([*git, 'checkout', '-q', '--detach', commit], check=True)
    return d


class Server:
    """The server on a port that is free."""

    def __init__(self, *options, **env):
        with socket.socket() as s:
            s.bind(('127.0.0.1', 0))
            self.port = s.getsockname()[1]
        self.run = subprocess.Popen([PROGRAM, '--port', str(self.port), '--log-level', 'error', *options], env={**os.environ, **env})
        for _ in range(100):
            try:
                urllib.request.urlopen(f'http://127.0.0.1:{self.port}/health').close()
                return
            except OSError:
                time.sleep(0.05)
        sys.exit('the server does not start')

    def __enter__(self):
        return self

    def __exit__(self, *_):
        self.run.terminate()
        self.run.wait()


def python():
    d = checkout('https://github.com/stumpylog/gotenberg-client', 'b45b9d8933223327f22cee06202248ac87e69bcb')
    env = f'{KEEP}/venv'
    if not os.path.exists(f'{env}/ready'):
        venv.create(env, with_pip=True)
        needs = ['pytest~=9.2', 'pytest-mock', 'pytest-rerunfailures', 'pytest-xdist', 'pytest-asyncio', 'pytest-httpx', 'httpx[http2]', 'httpx2[http2]', 'niquests', 'requests', 'responses', 'magika', 'python-magic', 'pikepdf', 'pypdf']
        pip = ['uv', 'pip', 'install', '--python', f'{env}/bin/python'] if shutil.which('uv') else [f'{env}/bin/pip', 'install']
        subprocess.run([*pip, '-q', *needs, d], check=True)
        open(f'{env}/ready', 'w').close()
    os.makedirs(f'{KEEP}/plugin', exist_ok=True)
    with open(f'{KEEP}/plugin/mucraft_server.py', 'w') as f:
        f.write(PLUGIN)

    class Quiet(http.server.SimpleHTTPRequestHandler):
        def log_message(self, *_):
            pass
    web = http.server.ThreadingHTTPServer(('127.0.0.1', 0), functools.partial(Quiet, directory=f'{d}/tests/docker/content'))
    threading.Thread(target=web.serve_forever, daemon=True).start()
    with Server('--chromium-allow-list=^file:///tmp/.*', '--chromium-allow-list=^http://localhost') as s:
        r = subprocess.run([f'{env}/bin/python', '-m', 'pytest', '-p', 'mucraft_server', '-p', 'no:cacheprovider', '-n', '4', '-q', '--tb=short'], cwd=d, stdout=subprocess.PIPE, text=True,
                           env={**os.environ, 'PYTHONPATH': f'{KEEP}/plugin', 'SDK_SERVER': str(s.port), 'SDK_WEB': str(web.server_port)})
    return r.stdout, re.findall(r'^(?:FAILED|ERROR) (\S+)', r.stdout, re.M), re.search(r'(\d+) passed', r.stdout)


def csharp():
    d = checkout('https://github.com/ChangemakerStudios/GotenbergSharpApiClient', '75cd270d4457019d141e242e1767c91ab3827149')
    word = 'testpass'  # What the tests sign in with.
    # No server of the build stays behind.
    env = {**os.environ, 'MSBUILDDISABLENODEREUSE': '1', 'UseSharedCompilation': 'false', 'DOTNET_CLI_TELEMETRY_OPTOUT': '1', 'DOTNET_NOLOGO': '1'}
    with Server('--api-enable-basic-auth', GOTENBERG_API_BASIC_AUTH_USERNAME='testuser', GOTENBERG_API_BASIC_AUTH_PASSWORD=word) as s:
        r = subprocess.run(['dotnet', 'test', '-f', 'net10.0', '-v', 'q', '--logger', 'console;verbosity=minimal'], cwd=f'{d}/test/GotenbergSharpClient.Tests', stdout=subprocess.PIPE, text=True,
                           env={**env, 'GOTENBERG_URL': f'http://localhost:{s.port}'})
    return r.stdout, re.findall(r'^  Failed (\S+)', r.stdout, re.M), re.search(r'Passed: +(\d+)', r.stdout)


def main():
    todo = sys.argv[1:] or list(KNOWN)
    if not set(todo) <= set(KNOWN):
        sys.exit(__doc__)
    os.makedirs(KEEP, exist_ok=True)
    bad = 0
    for what in todo:
        said, failed, passed = globals()[what]()
        new = [t for t in failed if not any(re.search(k, t) for k, _ in KNOWN[what])]
        if new or not passed:
            print(said)
            bad += 1
        print(f'{what}: {passed[1] if passed else 0} pass, {len(failed)} fail, of these {len(new)} that should not')
        for k, why in KNOWN[what]:
            print(f'  {sum(bool(re.search(k, t)) for t in failed)}: {why}')
        for t in new:
            print(f'  FAIL {t}')
    sys.exit(1 if bad else 0)


main()
