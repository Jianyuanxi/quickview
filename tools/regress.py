"""界面渲染回归：用无头 Edge 跑 ui/app.js 的真实渲染路径（不经 exe），逐页截图；再逐页对比两次结果。

  python tools/regress.py shot <ui 目录> <输出目录> <文件或清单.txt>...   每页一张 PNG，控制台报错写进 log.txt
  python tools/regress.py diff <旧目录> <新目录> [对比图目录]             列出有像素差异的页，左旧右新拼图

改 ui/vendor 补丁前先对旧版（git archive HEAD ui | tar -x -C <目录>）跑一遍 shot，改完再跑一遍，用 diff 看动到了哪些页。
只覆盖页面自己能渲染的格式（docx/pptx/xlsx/md/csv/文本/图片/压缩包）；PDF、缩略图、OCR 要在真机的 exe 里看。
"""
import hashlib, os, re, sys, threading
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from urllib.parse import unquote
sys.stdout.reconfigure(encoding='utf-8')

KINDS = {'docx': 'docx', 'pptx': 'pptx', 'xlsx': 'sheet', 'xls': 'sheet', 'md': 'md', 'csv': 'csv', 'zip': 'zip',
         'png': 'image', 'jpg': 'image', 'jpeg': 'image', 'gif': 'image', 'webp': 'image', 'svg': 'image'}
MIME = {'html': 'text/html; charset=utf-8', 'js': 'text/javascript; charset=utf-8', 'mjs': 'text/javascript', 'css': 'text/css', 'svg': 'image/svg+xml'}
MAX_PAGES = 60


def shot(ui, out, items):
    from playwright.sync_api import sync_playwright
    files = []
    for it in items:
        files += [l.strip() for l in open(it, encoding='utf-8-sig') if l.strip()] if it.endswith('.txt') else [it]
    os.makedirs(out, exist_ok=True)

    class H(BaseHTTPRequestHandler):
        def do_GET(self):
            p = unquote(self.path.split('?')[0]).lstrip('/')
            try:
                path = files[int(p[2:])] if p.startswith('f/') else os.path.join(ui, p or 'index.html')
                b = open(path, 'rb').read()
            except (OSError, ValueError):
                self.send_response(404); self.end_headers(); return
            self.send_response(200)
            self.send_header('Content-Type', MIME.get(path.rsplit('.', 1)[-1].lower(), 'application/octet-stream'))
            self.send_header('Content-Length', str(len(b))); self.end_headers()
            self.wfile.write(b)

        def do_POST(self):
            self.send_response(404); self.end_headers()

        def log_message(self, *a): pass

    srv = ThreadingHTTPServer(('127.0.0.1', 0), H)
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    log = open(os.path.join(out, 'log.txt'), 'w', encoding='utf-8')
    with sync_playwright() as pw:
        # 必须禁扩展：否则 Edge 会装上账号同步的 IDM、Dark Reader，抢下载、反色
        br = pw.chromium.launch(channel='msedge', args=['--disable-extensions', '--disable-sync',
                                f'--host-resolver-rules=MAP peek.localhost:80 127.0.0.1:{srv.server_port}'])
        for i, f in enumerate(files):
            name, ext = os.path.basename(f), f.rsplit('.', 1)[-1].lower()
            key = hashlib.md5(f.encode()).hexdigest()[:6] + '_' + re.sub(r'[^\w.-]', '_', name)[:50]
            pg = br.new_page(viewport={'width': 1200, 'height': 800})
            pg.add_init_script('window.ipc={postMessage(){}}')
            errs = []
            pg.on('console', lambda m: errs.append(m.text) if m.type in ('error', 'warning') else None)
            pg.on('pageerror', lambda e: errs.append('pageerror ' + str(e)))
            try:
                pg.goto('http://peek.localhost/index.html')
                info = {'name': name, 'path': f, 'url': f'http://peek.localhost/f/{i}', 'ext': ext, 'kind': KINDS.get(ext, 'text'),
                        'size': os.path.getsize(f), 'sizeText': '', 'exists': True, 'isDir': False, 'sized': True, 'index': 0, 'total': 1}
                ms = pg.evaluate('async i=>{const t=performance.now();await peek.show(i);return Math.round(performance.now()-t)}', info)
                pg.wait_for_timeout(1500)   # 图片解码、图表动画
                els = pg.query_selector_all('section.docx, .pptx-preview-slide-wrapper')
                card = pg.evaluate('document.querySelector(".card .sub")?.textContent||""')
                for n, e in enumerate(els[:MAX_PAGES]):
                    e.screenshot(path=os.path.join(out, f'{key}_{n + 1:02}.png'), animations='disabled')
                if not els:
                    pg.screenshot(path=os.path.join(out, f'{key}_00.png'))
                line = f'{len(els)} 页 {ms} ms {card} {f}'
            except Exception as e:
                line = f'FAIL {f}: {e}'
            print(line, flush=True)
            log.write(line + '\n' + ''.join('    ' + x[:300] + '\n' for x in dict.fromkeys(errs)))
            pg.close()
        br.close()


def diff(a, b, sheet=None):
    from PIL import Image, ImageChops
    na, nb = ({x for x in os.listdir(d) if x.endswith('.png')} for d in (a, b))
    for x in sorted(na ^ nb):
        print('只在', '旧' if x in na else '新', x)
    same = 0
    for x in sorted(na & nb):
        p, q = (Image.open(os.path.join(d, x)).convert('RGB') for d in (a, b))
        if p.size == q.size:
            d = ImageChops.difference(p, q).convert('L').point(lambda v: 255 if v > 24 else 0)
            if not d.getbbox():
                same += 1
                continue
            pct = d.histogram()[255] * 100 / (p.width * p.height)
            print(f'{pct:6.2f}%  {x}  {d.getbbox()}')
        else:
            print(f'尺寸 {p.size} -> {q.size}  {x}')
        if sheet:
            os.makedirs(sheet, exist_ok=True)
            s = Image.new('RGB', (p.width + q.width + 10, max(p.height, q.height)), 'red')
            s.paste(p, (0, 0)); s.paste(q, (p.width + 10, 0)); s.save(os.path.join(sheet, x))
    print(f'相同 {same} 页，共有 {len(na & nb)} 页')


if __name__ == '__main__':
    {'shot': lambda a: shot(a[0], a[1], a[2:]), 'diff': lambda a: diff(*a)}[sys.argv[1]](sys.argv[2:])
