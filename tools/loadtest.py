#!/usr/bin/env python3
"""Loads HTTP servers with the routes of Gotenberg and says how they bear it.

usage: tools/loadtest.py [-s SECONDS] [-c 1,8,32] [-k CORES] [-t TASK,...] [-o FILE.json] MODE [NAME=URL[@CGROUP]]...

  MODE   speed   each task alone, for SECONDS with each number of clients: requests a second, and how
                 long the middle one, 95 and 99 of 100 and the slowest take
         burst   500 requests at the same moment
         soak    all tasks mixed, 32 clients, for SECONDS: and whether memory grows
         big     single large tasks

`mucraft` is started on CORES (as 16-19; all) in place of a URL. Another server is given with its
address and, to see its memory, the folder of its control group, as
gotenberg=http://127.0.0.1:3010@/sys/fs/cgroup/system.slice/docker-ID.scope. Memory is what programs
have for themselves (anonymous and shared), not files that are cached.

The files are those that clients of Gotenberg test with (tools/sdktest.py gets them to out/sdk, or
$MUCRAFT_SDK) and web pages made here. An answer counts when it is a PDF; the first of each task is
kept in out/loadtest to look at. A server without /forms/pdf gets the routes and fields of Gotenberg 8, others those of 9. $MUCRAFT names the program (target/release/mucraft-server).
"""
import getopt, http.client, json, multiprocessing as mp, os, re, subprocess, sys, threading, time, urllib.parse

ROOT = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
SDK = os.path.abspath(os.environ.get('MUCRAFT_SDK', f'{ROOT}/out/sdk'))
PROGRAM = os.path.abspath(os.environ.get('MUCRAFT', f'{ROOT}/target/release/mucraft-server'))
KEEP = f'{ROOT}/out/loadtest'
GO, NET, PY = f'{SDK}/gotenberg-go-client/test/data', f'{SDK}/GotenbergSharpApiClient/examples/resources', f'{SDK}/gotenberg-client/tests/samples'
HTML, OFFICE, PDF = '/forms/chromium/convert/', '/forms/libreoffice/convert', '/forms/pdf/'


def table(rows):
    """A report with a table of so many rows."""
    row = '<tr><td>{0}</td><td>Article {0} with a name</td><td>{1}</td><td>{2:.2f}</td><td class=r>{3:.2f}</td></tr>'
    body = ''.join(row.format(i, i % 17 + 1, i * 1.37 % 90, (i % 17 + 1) * (i * 1.37 % 90)) for i in range(1, rows + 1))
    return ('<!DOCTYPE html><html><head><meta charset=utf-8><title>Report</title><style>body{font:11px Arial}h1{color:#234}'
            'table{border-collapse:collapse;width:100%}td,th{border:1px solid #bbb;padding:3px 6px}thead{background:#e8eef5}'
            'tr:nth-child(even){background:#f7f7f7}.r{text-align:right;font-weight:bold}.top{display:flex;justify-content:space-between}'
            '</style></head><body><div class=top><h1>Report</h1><div>No. 2026-17<br>23 December 2026</div></div><table><thead><tr>'
            f'<th>#<th>Article<th>Pieces<th>Price<th>Sum</tr></thead><tbody>{body}</tbody></table></body></html>').encode()


def files(folder, *names):
    """Files to send. Web pages without what they get from other servers: those are not to be loaded."""
    out = []
    for n in names:
        d = open(f'{folder}/{n}', 'rb').read()
        if n.endswith('.html'):
            d = re.sub(rb'<(?:link|img)[^>]*"https?://[^>]*>', b'', d)
        out.append((os.path.basename(n), d))
    return out


def tasks():
    pdf = files(f'{GO}/pdf', 'gotenberg.pdf')[0][1]
    page = ['index.html', 'header.html', 'footer.html', 'style.css', 'img.gif', 'font.woff']
    return {
        'web page: an invoice': (HTML + 'html', [('index.html', table(12))], {}),
        'web page of the SDK, header, footer, font': (HTML + 'html', files(f'{GO}/html', *page), {}),
        'web page: a table of 2000 rows': (HTML + 'html', [('index.html', table(2000))], {}),
        'Markdown of the SDK': (HTML + 'markdown', files(f'{GO}/markdown', *page, 'paragraph1.md', 'paragraph2.md', 'paragraph3.md'), {}),
        'Word document of the SDK': (OFFICE, files(f'{GO}/libreoffice', 'document.docx'), {}),
        'text document with pictures (ODT)': (OFFICE, files(PY, 'sample-with-images.odt'), {}),
        'workbook (XLSX)': (OFFICE, files(PY, 'sample.xlsx'), {}),
        'merging 10 PDF files': (PDF + 'merge', [(f'{i:02}.pdf', pdf) for i in range(10)], {}),
        'encrypting a PDF file': (PDF + 'encrypt', [('a.pdf', pdf)], {'userPassword': 'reader', 'ownerPassword': 'owner'}),
    }


def large():
    pdf = files(f'{GO}/pdf', 'gotenberg.pdf')[0][1]
    word = files(f'{GO}/libreoffice', 'document.docx')[0][1]
    return {
        'web page: a table of 20 000 rows': (HTML + 'html', [('index.html', table(20_000))], {}),
        'web page: a table of 100 000 rows': (HTML + 'html', [('index.html', table(100_000))], {}),
        'Word document of 1800 pages': (OFFICE, files(f'{NET}/OfficeDocs', 'Visual-Studio-NOTICE.docx'), {}),
        '100 Word documents merged into one': (OFFICE, [(f'{i:03}.docx', word) for i in range(100)], {'merge': 'true'}),
        'merging 500 PDF files, 100 MB': (PDF + 'merge', [(f'{i:03}.pdf', pdf) for i in range(500)], {}),
    }


def request(server, task):
    route, parts, fields = task
    if server['old']:
        route = route.replace('/forms/pdf/', '/forms/pdfengines/')
    elif 'merge' in fields:
        fields = {'stages': '[{"op":"merge"}]'}
    b, out = 'a7c3f1-mucraft-loadtest', []
    for k, v in fields.items():
        out.append(f'--{b}\r\nContent-Disposition: form-data; name="{k}"\r\n\r\n{v}\r\n'.encode())
    for name, data in parts:
        out += [f'--{b}\r\nContent-Disposition: form-data; name="files"; filename="{name}"\r\nContent-Type: application/octet-stream\r\n\r\n'.encode(), data, b'\r\n']
    return route, b''.join(out) + f'--{b}--\r\n'.encode(), {'Content-Type': f'multipart/form-data; boundary={b}'}


def client(url, asks, start, until, seed, results, limit):
    """One after the other until the time is over: (task, seconds, whether it went well, status)."""
    u, c, out, i = urllib.parse.urlsplit(url), None, [], seed
    time.sleep(max(0, start - time.time()))
    while time.time() < until or not out:
        k, t = i % len(asks), time.perf_counter()
        i += 1
        try:
            c = c or http.client.HTTPConnection(u.hostname, u.port, timeout=limit)
            c.request('POST', *asks[k])
            r = c.getresponse()
            d = r.read()
            ok, status = r.status == 200 and d[:5] == b'%PDF-', r.status
            if r.will_close:
                c.close()
                c = None
        except Exception as e:
            ok, status, c = False, type(e).__name__, None
        out.append((k, time.perf_counter() - t, ok, status))
    results.put(out)


class Memory(threading.Thread):
    """The most memory that a server has, in MB, looked at ten times a second."""

    def __init__(self, server):
        super().__init__(daemon=True)
        self.server, self.most, self.on = server, 0, True
        self.start()

    @staticmethod
    def now(server):
        if server.get('group'):
            s = dict(l.split() for l in open(server['group'] + '/memory.stat'))
            return (int(s['anon']) + int(s['shmem'])) / 1e6
        if server.get('pid'):
            s = open(f'/proc/{server["pid"]}/status').read()
            return sum(int(x) for x in re.findall(r'Rss(?:Anon|Shmem):\s*(\d+)', s)) / 1e3
        return 0

    def run(self):
        while self.on:
            self.most = max(self.most, self.now(self.server))
            time.sleep(.1)

    def end(self):
        self.on = False
        self.join()
        return self.most


def load(server, asks, clients, seconds, limit=120):
    asks, q = [request(server, a) for a in asks], mp.Queue()
    m, start = Memory(server), time.time() + .3 + clients / 200
    ps = [mp.Process(target=client, args=(server['url'], asks, start, start + seconds, i, q, limit)) for i in range(clients)]
    [p.start() for p in ps]
    got = [r for _ in ps for r in q.get()]
    took = time.time() - start
    [p.join() for p in ps]
    t = sorted(r[1] for r in got if r[2])
    at = lambda p: t[min(len(t) - 1, int(len(t) * p))] * 1000 if t else None
    bad = {}
    for r in got:
        if not r[2]:
            bad[str(r[3])] = bad.get(str(r[3]), 0) + 1
    return {'clients': clients, 'good': len(t), 'bad': bad, 'seconds': took, 'rate': len(t) / took, 'p50': at(.5), 'p95': at(.95), 'p99': at(.99), 'max': at(1), 'memory': m.end()}


def keep(server, name, task):
    """One answer to look at; says how large it is."""
    route, body, head = request(server, task)
    u = urllib.parse.urlsplit(server['url'])
    c = http.client.HTTPConnection(u.hostname, u.port, timeout=600)
    t = time.perf_counter()
    c.request('POST', route, body, head)
    r = c.getresponse()
    d = r.read()
    t = time.perf_counter() - t
    f = f'{KEEP}/{re.sub("[^a-z0-9]+", "-", name.lower())}.{server["name"]}.pdf'
    open(f, 'wb').write(d)
    i = subprocess.run([PROGRAM, 'info', '-p', 'reader', f], capture_output=True, text=True).stdout
    n = re.search(r'Pages:\s*(\d+)', i)
    return {'seconds': t, 'status': r.status, 'bytes': len(d), 'pages': int(n[1]) if n else None}


def show(name, server, r):
    ms = lambda v: '-' if v is None else f'{v:.0f}' if v >= 10 else f'{v:.1f}'
    print(f'{name[:44]:44} {server["name"]:10} {r["clients"]:4} clients {r["rate"]:8.1f}/s  middle {ms(r["p50"]):>6}  95 % {ms(r["p95"]):>6}  '
          f'99 % {ms(r["p99"]):>6}  slowest {ms(r["max"]):>6} ms  {r["memory"]:6.0f} MB  good {r["good"]}{"  BAD " + str(r["bad"]) if r["bad"] else ""}', flush=True)


def main():
    o, a = getopt.getopt(sys.argv[1:], 's:c:k:t:o:h')
    o = dict(o)
    if '-h' in o or not a:
        return print(__doc__)
    mode, seconds, counts = a[0], float(o.get('-s', 10)), [int(c) for c in o.get('-c', '1,8,32').split(',')]
    os.makedirs(KEEP, exist_ok=True)
    servers, child, out = [], None, []
    for s in a[1:] or ['mucraft']:
        name, _, rest = s.partition('=')
        url, _, group = rest.partition('@')
        if not rest:
            url = 'http://127.0.0.1:3019'
            pin = ['taskset', '-c', o['-k']] if '-k' in o else []
            child = subprocess.Popen(pin + [PROGRAM, '--api-port', '3019', '--log-level', 'error'])
        servers.append({'name': name, 'url': url, 'group': group, 'pid': None if rest else child.pid, 'old': False})
        for _ in range(600):
            try:
                c = http.client.HTTPConnection(urllib.parse.urlsplit(url).netloc, timeout=5)
                c.request('GET', '/health')
                if c.getresponse().status == 200:
                    c = http.client.HTTPConnection(urllib.parse.urlsplit(url).netloc, timeout=5)
                    c.request('GET', '/forms/pdf/merge')
                    servers[-1]['old'] = c.getresponse().status == 404
                    break
            except OSError:
                pass
            time.sleep(.01)
    try:
        all_tasks = {n: t for n, t in (large() if mode == 'big' else tasks()).items() if '-t' not in o or any(w in n for w in o['-t'].split(','))}
        for s in servers:
            print(f'{s["name"]}: {Memory.now(s):.0f} MB before')
        if mode in ('speed', 'big'):
            for name, task in all_tasks.items():
                for s in servers:
                    m = Memory(s)
                    first = keep(s, name, task)
                    first['memory'] = m.end()
                    print(f'{name[:44]:44} {s["name"]:10} first: {first["seconds"] * 1000:.0f} ms, {first["pages"]} pages, {first["bytes"] / 1000:.0f} kB, status {first["status"]}, {first["memory"]:.0f} MB', flush=True)
                    out.append({'mode': 'first', 'task': name, 'server': s['name'], **first})
                    for c in counts if mode == 'speed' else []:
                        r = load(s, [task], c, seconds)
                        out.append({'mode': mode, 'task': name, 'server': s['name'], **r})
                        show(name, s, r)
        elif mode == 'burst':
            for name in list(all_tasks)[:1] + [n for n in all_tasks if n.startswith('Word document of the')]:
                for s in servers:
                    r = load(s, [all_tasks[name]], 500, 0, 300)
                    out.append({'mode': mode, 'task': name, 'server': s['name'], **r})
                    show(name, s, r)
                    print(f'    all answered after {r["seconds"]:.1f} s', flush=True)
        elif mode == 'soak':
            for s in servers:
                part = max(10, seconds / 10)
                for i in range(int(seconds / part)):
                    r = load(s, list(all_tasks.values()), 32, part)
                    r['after'] = Memory.now(s)
                    out.append({'mode': mode, 'task': f'part {i + 1}', 'server': s['name'], **r})
                    show(f'mixed, part {i + 1}, {r["after"]:.0f} MB left after', s, r)
    finally:
        if child:
            child.terminate()
            child.wait()
        if '-o' in o:
            json.dump(out, open(o['-o'], 'w'), indent=1)


if __name__ == '__main__':
    main()
