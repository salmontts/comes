#!/usr/bin/env python3
"""Powtarzalny benchmark tokenów i czasu: COMES vs Hermes na tym samym lokalnym modelu.

Jak to działa: między agentem a serwerem modelu (LM Studio / Ollama) stawiamy przezroczyste
proxy zgodne z OpenAI. Proxy zapisuje każde zapytanie: ile bajtów, ile wiadomości, ile narzędzi,
ile tokenów policzył serwer (`usage`), czas do pierwszego bajtu i czas całości. Dzięki temu
mierzymy to, co agent naprawdę wysyła, a nie to, co o sobie deklaruje.

Agenci nie ruszają prawdziwych danych użytkownika:
- COMES dostaje własny katalog danych (kopia config.toml + migawka graph.db przez backup SQLite),
- Hermes dostaje własny HERMES_HOME (kopia małych plików, duże katalogi z kodem jako dowiązania).
Oba configi są przepisane tak, żeby wskazywały na proxy.

Tylko stdlib. Przykład:
    python3 -I bench.py --upstream http://127.0.0.1:1234/v1 --model qwen/qwen3.8-27b
    python3 -I bench.py --selftest
"""
from __future__ import annotations

import argparse
import http.client
import http.server
import json
import os
import re
import shutil
import sqlite3
import statistics
import subprocess
import sys
import threading
import time
import urllib.parse
from pathlib import Path

HERE = Path(__file__).resolve().parent
COMES_REPO = HERE.parent.parent
REAL_COMES_HOME = Path(os.environ.get("COMES_HOME") or Path.home() / "Library/Application Support/comes")
REAL_HERMES_HOME = Path(os.environ.get("HERMES_HOME") or Path.home() / ".hermes")
# Duże katalogi Hermesa: kod, interpretery, cache. Dowiązujemy zamiast kopiować.
HERMES_LINK = {"hermes-agent", "tools", "installs"}
# Rzeczy, których kopia nie potrzebuje (cache, logi, gniazda, blokady, pid-y).
HERMES_SKIP = {"cache", "logs", "image_cache", "audio_cache", "backups", "gateway.sock", "gateway.pid", "gateway.lock"}


def say(msg: str) -> None:
    print(f"==> {msg}", flush=True)


def warn(msg: str) -> None:
    print(f"!! {msg}", file=sys.stderr, flush=True)


# ---------------------------------------------------------------- proxy

class Recorder:
    """Zbiera rekordy zapytań dla bieżącego przebiegu."""

    def __init__(self) -> None:
        self.lock = threading.Lock()
        self.records: list[dict] = []

    def take(self) -> list[dict]:
        with self.lock:
            out, self.records = self.records, []
        return out

    def add(self, rec: dict) -> None:
        with self.lock:
            self.records.append(rec)


def describe_request(body: bytes) -> dict:
    info: dict = {"req_bytes": len(body)}
    try:
        data = json.loads(body)
    except ValueError:
        return info
    msgs = data.get("messages") or []
    tools = data.get("tools") or []
    sys_chars = 0
    for m in msgs:
        if m.get("role") in ("system", "developer"):
            c = m.get("content")
            sys_chars += len(c) if isinstance(c, str) else len(json.dumps(c, ensure_ascii=False))
    info.update(
        model=data.get("model"),
        stream=bool(data.get("stream")),
        n_messages=len(msgs),
        system_chars=sys_chars,
        n_tools=len(tools),
        tools_bytes=len(json.dumps(tools, ensure_ascii=False).encode()) if tools else 0,
    )
    return info


def usage_from_response(raw: bytes, streamed: bool) -> dict | None:
    """Wyciąga `usage` z odpowiedzi zwykłej albo strumienia SSE (ostatni fragment z usage)."""
    if not streamed:
        try:
            return json.loads(raw).get("usage")
        except (ValueError, AttributeError):
            return None
    found = None
    for line in raw.splitlines():
        line = line.strip()
        if not line.startswith(b"data:"):
            continue
        payload = line[5:].strip()
        if payload == b"[DONE]":
            continue
        try:
            u = json.loads(payload).get("usage")
        except (ValueError, AttributeError):
            continue
        if u:
            found = u
    return found


def make_proxy(upstream: str, recorder: Recorder):
    up = urllib.parse.urlsplit(upstream)
    up_prefix = up.path.rstrip("/")  # np. /v1

    class Handler(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):  # cisza
            pass

        def _forward(self) -> None:
            length = int(self.headers.get("Content-Length") or 0)
            body = self.rfile.read(length) if length else b""
            # Ścieżka klienta to /v1/...; zamieniamy prefiks /v1 na prefiks upstreamu.
            # Inne ścieżki (np. natywne /api/v0/... LM Studio do ładowania modelu) idą do korzenia upstreamu.
            path = self.path
            target = up_prefix + path[3:] if path.startswith("/v1") else path
            headers = {k: v for k, v in self.headers.items() if k.lower() not in ("host", "content-length", "accept-encoding", "connection")}
            conn_cls = http.client.HTTPSConnection if up.scheme == "https" else http.client.HTTPConnection
            t0 = time.perf_counter()
            conn = conn_cls(up.hostname, up.port, timeout=3600)
            try:
                conn.request(self.command, target, body=body or None, headers=headers)
                resp = conn.getresponse()
            except OSError as e:
                self.send_error(502, f"upstream: {e}")
                return
            self.send_response(resp.status)
            for k, v in resp.getheaders():
                if k.lower() not in ("transfer-encoding", "content-length", "connection"):
                    self.send_header(k, v)
            self.send_header("Transfer-Encoding", "chunked")
            self.send_header("Connection", "close")
            self.end_headers()
            chunks = []
            ttfb = None
            while True:
                piece = resp.read1(65536) if hasattr(resp, "read1") else resp.read(65536)
                if not piece:
                    break
                if ttfb is None:
                    ttfb = time.perf_counter() - t0
                chunks.append(piece)
                try:
                    self.wfile.write(b"%x\r\n%s\r\n" % (len(piece), piece))
                    self.wfile.flush()
                except OSError:
                    break
            try:
                self.wfile.write(b"0\r\n\r\n")
            except OSError:
                pass
            total = time.perf_counter() - t0
            conn.close()
            if self.command == "POST" and "completions" in self.path:
                rec = describe_request(body)
                raw = b"".join(chunks)
                u = usage_from_response(raw, rec.get("stream", False) or b"data:" in raw[:200])
                rec.update(
                    path=self.path, status=resp.status, ttfb_s=round(ttfb or total, 3), total_s=round(total, 3),
                    prompt_tokens=(u or {}).get("prompt_tokens"), completion_tokens=(u or {}).get("completion_tokens"),
                    usage_reported=bool(u),
                )
                recorder.add(rec)

        do_GET = do_POST = _forward

    return Handler


def start_server(handler) -> tuple[http.server.ThreadingHTTPServer, int]:
    srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), handler)
    srv.daemon_threads = True
    threading.Thread(target=srv.serve_forever, daemon=True).start()
    return srv, srv.server_address[1]


# ---------------------------------------------------------------- izolowane katalogi agentów

def prepare_comes_home(root: Path, proxy_url: str, model: str) -> Path:
    home = root / "comes-home"
    if home.exists():
        shutil.rmtree(home)
    home.mkdir(parents=True)
    cfg = (REAL_COMES_HOME / "config.toml").read_text() if (REAL_COMES_HOME / "config.toml").exists() else ""
    cfg = re.sub(r'(?m)^default_model\s*=.*$', 'default_model = "bench"', cfg)
    if "default_model" not in cfg:
        cfg = 'default_model = "bench"\n' + cfg
    # Sekcja [models.bench] musi być na końcu, żeby nie wpaść do innej tabeli.
    cfg += f'\n# Dopisane przez scripts/bench.\n[models.bench]\nprovider = "ollama"\nmodel = "{model}"\nbase_url = "{proxy_url}"\n'
    (home / "config.toml").write_text(cfg)
    src_db = REAL_COMES_HOME / "graph.db"
    if src_db.exists():
        # Backup SQLite = spójna migawka nawet przy działającym demonie i WAL.
        with sqlite3.connect(f"file:{src_db}?mode=ro", uri=True) as src, sqlite3.connect(home / "graph.db") as dst:
            src.backup(dst)
    if (REAL_COMES_HOME / "plugins").is_dir():
        shutil.copytree(REAL_COMES_HOME / "plugins", home / "plugins")
    return home


def _skip_special(directory: str, names: list[str]) -> list[str]:
    """Pomija gniazda, blokady i pid-y działającej bramki Hermesa (nie da się ich skopiować)."""
    skip = []
    for n in names:
        p = Path(directory) / n
        if n.endswith((".lock", ".pid", ".sock")) or not (p.is_symlink() or p.is_dir() or p.is_file()):
            skip.append(n)
    return skip


def stop_hermes_gateway(home: Path) -> None:
    """`hermes -z` zostawia w tle bramkę z otwartym state.db. Zatrzymujemy tylko tę z naszego HERMES_HOME."""
    for path in {str(home), str(home.resolve())}:
        subprocess.run(["pkill", "-f", path], capture_output=True)
    time.sleep(1)


def prepare_hermes_home(root: Path, proxy_url: str, upstream: str) -> Path:
    home = root / "hermes-home"
    stop_hermes_gateway(home)
    if home.exists():
        shutil.rmtree(home)
    home.mkdir(parents=True)
    for entry in REAL_HERMES_HOME.iterdir():
        name = entry.name
        if name in HERMES_SKIP or name.endswith((".lock", ".pid", ".sock")):
            continue
        dst = home / name
        if name in HERMES_LINK:
            dst.symlink_to(entry)
        elif name.endswith(".db"):
            with sqlite3.connect(f"file:{entry}?mode=ro", uri=True) as s, sqlite3.connect(dst) as d:
                s.backup(d)
        elif name.endswith((".db-wal", ".db-shm")):
            continue  # zawarte w backupie powyżej
        elif entry.is_dir():
            shutil.copytree(entry, dst, symlinks=True, ignore=_skip_special)
        else:
            shutil.copy2(entry, dst)
    cfg_path = home / "config.yaml"
    if cfg_path.exists():
        cfg = cfg_path.read_text()
        new = re.sub(r'(?m)^(\s*base_url:\s*)["\']?[^"\'\n#]*["\']?', lambda m: f'{m.group(1)}"{proxy_url}"', cfg, count=1)
        if new == cfg:
            warn("config.yaml Hermesa bez base_url; polegam na LM_BASE_URL")
        cfg_path.write_text(new)
    return home


# ---------------------------------------------------------------- przebiegi

def load_tasks(path: Path) -> list[str]:
    return [ln.strip() for ln in path.read_text().splitlines() if ln.strip() and not ln.lstrip().startswith("#")]


def agent_commands(args, comes_home: Path | None, hermes_home: Path | None, proxy_url: str) -> dict:
    agents = {}
    if "comes" in args.agents:
        exe = str(Path(args.comes_bin).resolve())
        agents["comes"] = {
            "argv": lambda task: [exe, "--home", str(comes_home), "chat", "--plain"],
            "stdin": lambda task: task + "\n",
            "env": {"COMES_HOME": str(comes_home)},
        }
    if "hermes" in args.agents:
        agents["hermes"] = {
            "argv": lambda task: [args.hermes_bin, "-z", task, "-m", args.model, "--provider", args.hermes_provider, "--yolo"],
            "stdin": lambda task: "",
            "env": {"HERMES_HOME": str(hermes_home), "LM_BASE_URL": proxy_url},
        }
    if "curl" in args.agents:  # tylko do --selftest
        agents["curl"] = {
            "argv": lambda task: ["curl", "-s", "-H", "Content-Type: application/json", "-d",
                                  json.dumps({"model": args.model, "stream": True, "messages": [{"role": "user", "content": task}]}),
                                  proxy_url + "/chat/completions"],
            "stdin": lambda task: "",
            "env": {},
        }
    return agents


def summarize_run(records: list[dict]) -> dict:
    pt = [r["prompt_tokens"] for r in records if r.get("prompt_tokens") is not None]
    est = [r["req_bytes"] // 4 for r in records]
    first = records[0] if records else {}
    return {
        "requests": len(records),
        "usage_reported": all(r.get("usage_reported") for r in records) if records else False,
        "prompt_tokens_sum": sum(pt) if pt else None,
        "prompt_tokens_peak": max(pt) if pt else None,
        "prompt_tokens_first": first.get("prompt_tokens"),
        "completion_tokens_sum": sum(r.get("completion_tokens") or 0 for r in records),
        "est_tokens_sum": sum(est),
        "req_bytes_peak": max((r["req_bytes"] for r in records), default=0),
        "system_chars_first": first.get("system_chars"),
        "tools_first": first.get("n_tools"),
        "tools_bytes_first": first.get("tools_bytes"),
        "ttfb_first_s": first.get("ttfb_s"),
        "model_time_s": round(sum(r.get("total_s") or 0 for r in records), 3),
    }


def run(args) -> int:
    out_dir = Path(args.out).resolve()
    work = out_dir / "work"
    work.mkdir(parents=True, exist_ok=True)
    recorder = Recorder()
    proxy, port = start_server(make_proxy(args.upstream, recorder))
    proxy_url = f"http://127.0.0.1:{port}/v1"
    say(f"proxy {proxy_url} -> {args.upstream}")

    comes_home = prepare_comes_home(work, proxy_url, args.model) if "comes" in args.agents else None
    hermes_home = prepare_hermes_home(work, proxy_url, args.upstream) if "hermes" in args.agents else None
    agents = agent_commands(args, comes_home, hermes_home, proxy_url)
    tasks = load_tasks(Path(args.tasks))
    stamp = time.strftime("%Y%m%d-%H%M%S")
    raw_path = out_dir / f"runs-{stamp}.jsonl"
    rows = []
    with raw_path.open("w") as raw:
        for rep in range(args.repeat):
            for ti, task in enumerate(tasks):
                for name, spec in agents.items():
                    recorder.take()
                    env = {**os.environ, **spec["env"]}
                    t0 = time.perf_counter()
                    try:
                        p = subprocess.run(spec["argv"](task), input=spec["stdin"](task), env=env, text=True,
                                           capture_output=True, timeout=args.timeout, cwd=work)
                        code, out = p.returncode, (p.stdout + p.stderr)
                    except subprocess.TimeoutExpired as e:
                        code, out = "timeout", str(e.stdout or "")
                    except FileNotFoundError as e:
                        code, out = "missing", str(e)
                    wall = round(time.perf_counter() - t0, 3)
                    time.sleep(0.2)  # niech proxy domknie ostatni rekord
                    recs = recorder.take()
                    row = {"agent": name, "task_index": ti, "task": task, "repeat": rep, "exit": code,
                           "wall_s": wall, **summarize_run(recs), "output_tail": out[-400:]}
                    raw.write(json.dumps({**row, "requests_detail": recs}, ensure_ascii=False) + "\n")
                    raw.flush()
                    rows.append(row)
                    mark = "==>" if code == 0 else "xx "
                    print(f"{mark} [{rep}] #{ti} {name:7} exit={code} wall={wall}s req={row['requests']} "
                          f"prompt_sum={row['prompt_tokens_sum']} peak={row['prompt_tokens_peak']} tools={row['tools_first']}",
                          flush=True)
    if hermes_home:
        stop_hermes_gateway(hermes_home)
    proxy.shutdown()
    md = report(rows, args)
    md_path = out_dir / f"report-{stamp}.md"
    md_path.write_text(md)
    print()
    print(md)
    say(f"surowe dane: {raw_path}")
    say(f"raport:      {md_path}")
    return 0 if all(r["exit"] == 0 for r in rows) else 1


def med(vals):
    vals = [v for v in vals if v is not None]
    return round(statistics.median(vals), 1) if vals else "-"


def report(rows: list[dict], args) -> str:
    agents = sorted({r["agent"] for r in rows})
    lines = [
        f"# Benchmark COMES vs Hermes ({time.strftime('%Y-%m-%d %H:%M')})",
        "",
        f"Model: `{args.model}` przez `{args.upstream}`. Zadań: {len({r['task_index'] for r in rows})}, powtórzeń: {args.repeat}.",
        "Wartości to mediany po wszystkich przebiegach danego agenta. Tokeny z pola `usage` serwera;"
        " gdy serwer go nie podał, kolumna `~tok` to szacunek bajty/4.",
        "",
        "| agent | ok | zapytań | prompt 1. zapytania | prompt suma | prompt szczyt | ~tok suma | system (znaki) | narzędzia | schematy (B) | TTFB 1. (s) | model (s) | ściana (s) |",
        "|---|---|---|---|---|---|---|---|---|---|---|---|---|",
    ]
    for a in agents:
        rs = [r for r in rows if r["agent"] == a]
        ok = sum(1 for r in rs if r["exit"] == 0)
        lines.append("| " + " | ".join(str(x) for x in [
            a, f"{ok}/{len(rs)}", med([r["requests"] for r in rs]), med([r["prompt_tokens_first"] for r in rs]),
            med([r["prompt_tokens_sum"] for r in rs]), med([r["prompt_tokens_peak"] for r in rs]),
            med([r["est_tokens_sum"] for r in rs]), med([r["system_chars_first"] for r in rs]),
            med([r["tools_first"] for r in rs]), med([r["tools_bytes_first"] for r in rs]),
            med([r["ttfb_first_s"] for r in rs]), med([r["model_time_s"] for r in rs]), med([r["wall_s"] for r in rs]),
        ]) + " |")
    lines += ["", "## Per zadanie (mediana prompt suma / ściana s)", "",
              "| # | zadanie | " + " | ".join(agents) + " |", "|---|---|" + "---|" * len(agents)]
    for ti in sorted({r["task_index"] for r in rows}):
        task = next(r["task"] for r in rows if r["task_index"] == ti)
        cells = []
        for a in agents:
            rs = [r for r in rows if r["agent"] == a and r["task_index"] == ti]
            cells.append(f"{med([r['prompt_tokens_sum'] or r['est_tokens_sum'] for r in rs])} / {med([r['wall_s'] for r in rs])}")
        lines.append(f"| {ti} | {task[:60]} | " + " | ".join(cells) + " |")
    return "\n".join(lines) + "\n"


# ---------------------------------------------------------------- selftest

def fake_upstream():
    """Udawany serwer OpenAI: zwykła odpowiedź albo SSE z usage na końcu."""

    class H(http.server.BaseHTTPRequestHandler):
        protocol_version = "HTTP/1.1"

        def log_message(self, *a):
            pass

        def do_POST(self):
            body = json.loads(self.rfile.read(int(self.headers["Content-Length"])))
            self.server.seen.append(self.path)
            prompt = sum(len(json.dumps(m)) for m in body.get("messages", [])) // 4
            usage = {"prompt_tokens": prompt, "completion_tokens": 3, "total_tokens": prompt + 3}
            if body.get("stream"):
                parts = [{"choices": [{"delta": {"content": w}}]} for w in ("ok", " ", "!")]
                parts.append({"choices": [], "usage": usage})
                data = b"".join(b"data: " + json.dumps(p).encode() + b"\n\n" for p in parts) + b"data: [DONE]\n\n"
                ctype = "text/event-stream"
            else:
                data = json.dumps({"choices": [{"message": {"content": "ok!"}}], "usage": usage}).encode()
                ctype = "application/json"
            self.send_response(200)
            self.send_header("Content-Type", ctype)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

        def do_GET(self):
            data = b'{"data":[{"id":"fake"}]}'
            self.send_response(200)
            self.send_header("Content-Length", str(len(data)))
            self.end_headers()
            self.wfile.write(data)

    return H


def selftest() -> int:
    srv, port = start_server(fake_upstream())
    srv.seen = []
    tmp = HERE / ".selftest"
    ns = argparse.Namespace(upstream=f"http://127.0.0.1:{port}/v1", model="fake", agents=["curl"], tasks=str(HERE / "tasks.txt"),
                            repeat=1, timeout=30, out=str(tmp), comes_bin="", hermes_bin="", hermes_provider="lmstudio")
    rc = run(ns)
    srv.shutdown()
    rows = [json.loads(l) for f in sorted(tmp.glob("runs-*.jsonl"))[-1:] for l in f.read_text().splitlines()]
    bad = [r for r in rows if r["requests"] != 1 or not r["usage_reported"] or not r["prompt_tokens_sum"]]
    shutil.rmtree(tmp, ignore_errors=True)
    if rc != 0 or bad or not rows:
        warn(f"selftest nieudany: rc={rc}, złych wierszy {len(bad)} z {len(rows)}")
        return 1
    say(f"selftest OK: {len(rows)} przebiegów, proxy policzyło usage ze strumienia SSE")
    return 0


def main() -> int:
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--upstream", default="http://127.0.0.1:1234/v1", help="serwer modelu zgodny z OpenAI (LM Studio: :1234, Ollama: :11434)")
    ap.add_argument("--model", default="qwen/qwen3.8-27b", help="nazwa modelu na serwerze (ta sama dla obu agentów)")
    ap.add_argument("--agents", nargs="+", default=["comes", "hermes"], choices=["comes", "hermes", "curl"])
    ap.add_argument("--tasks", default=str(HERE / "tasks.txt"))
    ap.add_argument("--repeat", type=int, default=3)
    ap.add_argument("--timeout", type=int, default=900, help="limit na jeden przebieg agenta, w sekundach")
    ap.add_argument("--out", default=str(HERE / "results"))
    ap.add_argument("--comes-bin", default=str(COMES_REPO / "target/release/comes"))
    ap.add_argument("--hermes-bin", default=shutil.which("hermes") or "hermes")
    ap.add_argument("--hermes-provider", default="lmstudio", help="lmstudio albo custom (dla Ollamy)")
    ap.add_argument("--selftest", action="store_true", help="sprawdza proxy na udawanym serwerze, bez agentów i modelu")
    args = ap.parse_args()
    if args.selftest:
        return selftest()
    if "comes" in args.agents and not Path(args.comes_bin).exists():
        warn(f"brak {args.comes_bin}: zbuduj `cargo build --release -p comes-cli`")
        return 2
    return run(args)


if __name__ == "__main__":
    sys.exit(main())
