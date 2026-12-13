#!/usr/bin/env python3
# Copyright 2026 gleisdreieck contributors. Licensed under the Apache License, Version 2.0.
"""LSP probe harness (docs/DESIGN-v4-lsp.md WP40): drives real language servers over stdio against a synced
workspace, the way OpenIDEA launches them, and prints pass/fail per probe.

    lsp_probe.py --workspace W --probes PROBES.json [--servers jdtls,kotlin-lsp,gopls] [--out DIR]

A probe file lists probes per server:

    {"probes": [
      {"server": "jdtls", "name": "…", "file": "java/x/Client.java", "at": "newBuilder", "occurrence": 1,
       "expect": {"uri": "regex matched against the definition URI"}},
      {"server": "jdtls", "name": "…", "file": "java/x/Client.java", "diagnostics": {"max_errors": 0}}
    ]}

`at` is a text of the file (the `occurrence`-th match, 1-based); the position is its first character plus `offset`
(default 1, inside the identifier). A definition probe passes when some returned location's URI matches
`expect.uri`; a diagnostics probe when the file's error count (severity 1) after the server settled is at most
`max_errors` (optionally only errors whose message matches `match`). A request probe
(`"request": "java-analyzer/projectClasspath"`) sends `{"uri": <file>}` and passes when the JSON result matches
`expect_json` (and not `reject_json`).

Servers (environment):
  jdtls        JDTLS_HOME (extracted jdt-language-server), JDTLS_JAVA (a JDK >= 25; default: the JBR of
               KOTLIN_LSP_HOME). Launched like OpenIDEA (languages/java.toml initialization options), with a
               fresh -data and -configuration directory under --out.
  kotlin-lsp   KOTLIN_LSP_HOME (extracted kotlin-server): bin/intellij-server --stdio.
  gopls        GOPLS (default: gopls on PATH); GOPACKAGESDRIVER and GOROOT from the workspace's
               .openidea/settings.toml [languages.go.modules.env] (as OpenIDEA passes them), the driver wrapped so
               that its stderr goes to <out>/gopackagesdriver.stderr. Without a configured driver and with
               GOPLS_PATH_PREPEND set, that directory goes first on gopls' PATH (the global gopackagesdriver shim).
  basedpyright BASEDPYRIGHT (basedpyright-langserver; optional).
  java-analyzer JAVA_ANALYZER (optional).
Exit: 0 every probe passed, 1 a probe failed, 2 usage or setup error.
"""

import argparse
import glob
import json
import os
import platform
import queue
import re
import shutil
import subprocess
import sys
import threading
import time
import urllib.parse


def uri_of(path):
    return "file://" + urllib.parse.quote(os.path.abspath(path))


def path_of(uri):
    if uri.startswith("file://"):
        return urllib.parse.unquote(uri[len("file://"):])
    return uri


class Server:
    """One language server over stdio (Content-Length framing)."""

    def __init__(self, name, cmd, env, cwd, log_dir, settings=None):
        self.name = name
        self.settings = settings or {}
        self.log = open(os.path.join(log_dir, name + ".stderr"), "wb")
        self.trace = open(os.path.join(log_dir, name + ".trace.jsonl"), "w")
        self.p = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=self.log, env=env,
                                  cwd=cwd)
        self.next_id = 0
        self.lock = threading.Lock()
        self.responses = {}
        self.cv = threading.Condition(self.lock)
        self.diags = {}
        self.diag_time = {}
        self.notes = []
        self.caps = {}
        self.t = threading.Thread(target=self._read, daemon=True)
        self.t.start()

    def _send(self, msg):
        body = json.dumps(msg).encode()
        self.trace.write(json.dumps({"out": msg})[:4000] + "\n")
        self.p.stdin.write(b"Content-Length: %d\r\n\r\n" % len(body) + body)
        self.p.stdin.flush()

    def _read(self):
        f = self.p.stdout
        while True:
            length = None
            while True:
                line = f.readline()
                if not line:
                    with self.cv:
                        self.cv.notify_all()
                    return
                line = line.strip()
                if not line:
                    break
                if line.lower().startswith(b"content-length:"):
                    length = int(line.split(b":")[1])
            if length is None:
                continue
            msg = json.loads(f.read(length))
            self.trace.write(json.dumps({"in": msg})[:4000] + "\n")
            self.trace.flush()
            if "id" in msg and "method" in msg:
                self._answer(msg)
            elif "id" in msg:
                with self.cv:
                    self.responses[msg["id"]] = msg
                    self.cv.notify_all()
            else:
                m = msg.get("method")
                p = msg.get("params")
                with self.cv:
                    if m == "textDocument/publishDiagnostics":
                        self.diags[p["uri"]] = p.get("diagnostics", [])
                        self.diag_time[p["uri"]] = time.time()
                    self.notes.append((time.time(), m, p))
                    self.cv.notify_all()

    def _answer(self, msg):
        m = msg["method"]
        result = None
        if m == "workspace/configuration":
            result = []
            for item in msg["params"].get("items", []):
                sec = item.get("section")
                v = self.settings
                for part in (sec.split(".") if sec else []):
                    v = v.get(part, {}) if isinstance(v, dict) else {}
                result.append(v if v != {} or sec else self.settings)
        elif m == "workspace/workspaceFolders":
            result = None
        self._send({"jsonrpc": "2.0", "id": msg["id"], "result": result})

    def request(self, method, params, timeout=120):
        with self.lock:
            self.next_id += 1
            rid = self.next_id
        self._send({"jsonrpc": "2.0", "id": rid, "method": method, "params": params})
        end = time.time() + timeout
        with self.cv:
            while rid not in self.responses:
                left = end - time.time()
                if left <= 0 or self.p.poll() is not None:
                    raise TimeoutError("%s: no reply to %s within %d s" % (self.name, method, timeout))
                self.cv.wait(left)
            r = self.responses.pop(rid)
        if "error" in r:
            raise RuntimeError("%s: %s failed: %s" % (self.name, method, r["error"]))
        return r.get("result")

    def notify(self, method, params):
        self._send({"jsonrpc": "2.0", "method": method, "params": params})

    def seen(self, method, pred=lambda p: True):
        with self.lock:
            return any(m == method and pred(p) for _, m, p in self.notes)

    def stop(self):
        try:
            self.request("shutdown", None, timeout=10)
            self.notify("exit", None)
        except Exception:
            pass
        try:
            self.p.wait(timeout=10)
        except subprocess.TimeoutExpired:
            self.p.kill()
        self.log.close()
        self.trace.close()


CLIENT_CAPS = {
    "workspace": {"configuration": True, "workspaceFolders": True, "didChangeWatchedFiles": {"dynamicRegistration": True}},
    "textDocument": {
        "synchronization": {"didSave": True},
        "definition": {"linkSupport": True},
        "publishDiagnostics": {"relatedInformation": True},
        "hover": {"contentFormat": ["plaintext"]},
    },
    "window": {"workDoneProgress": True},
}

LANG = {".java": "java", ".kt": "kotlin", ".go": "go", ".py": "python"}


def java25():
    j = os.environ.get("JDTLS_JAVA")
    if j:
        return j
    k = os.environ.get("KOTLIN_LSP_HOME", "")
    for cand in [os.path.join(k, "jbr/Contents/Home/bin/java"), os.path.join(k, "jbr/bin/java")]:
        if os.path.exists(cand):
            return cand
    return "java"


def jdtls_cmd(out):
    home = os.environ.get("JDTLS_HOME")
    if not home:
        raise SystemExit("lsp_probe: JDTLS_HOME is not set")
    launcher = sorted(glob.glob(os.path.join(home, "plugins/org.eclipse.equinox.launcher_*.jar")))
    if not launcher:
        raise SystemExit("lsp_probe: no equinox launcher in %s" % home)
    sysname = {"Darwin": "mac", "Linux": "linux"}.get(platform.system(), "win")
    arch = "_arm" if platform.machine() in ("arm64", "aarch64") else ""
    cfg_src = os.path.join(home, "config_%s%s" % (sysname, arch))
    cfg = os.path.join(out, "jdtls-config")
    data = os.path.join(out, "jdtls-data")
    shutil.rmtree(cfg, ignore_errors=True)
    shutil.rmtree(data, ignore_errors=True)
    shutil.copytree(cfg_src, cfg)
    return [java25(), "-Declipse.application=org.eclipse.jdt.ls.core.id1", "-Dosgi.bundles.defaultStartLevel=4",
            "-Declipse.product=org.eclipse.jdt.ls.core.product", "-Dosgi.checkConfiguration=true",
            "-Dlog.level=ALL", "-Xms1G", "--add-modules=ALL-SYSTEM", "--add-opens", "java.base/java.util=ALL-UNNAMED",
            "--add-opens", "java.base/java.lang=ALL-UNNAMED", "-jar", launcher[-1], "-configuration", cfg, "-data", data]


# OpenIDEA's languages/java.toml initialization options (settings.java).
JDTLS_SETTINGS = {"java": {
    "autobuild": {"enabled": True},
    "maven": {"downloadSources": False, "updateSnapshots": False},
    "eclipse": {"downloadSources": True},
    "references": {"includeDecompiledSources": True},
    "referencesCodeLens": {"enabled": False},
    "signatureHelp": {"enabled": True},
    "symbols": {"includeGeneratedCode": True},
    "configuration": {"updateBuildConfiguration": "automatic"},
    "project": {"referencedLibraries": ["lib/**/*.jar"]},
    "import": {"generatesMetadataFilesAtProjectRoot": False,
               "exclusions": ["**/node_modules/**", "**/.metadata/**", "**/archetype-resources/**",
                              "**/META-INF/maven/**"],
               "maven": {"enabled": True}, "gradle": {"enabled": True, "wrapper": {"enabled": True}}},
}}


def settings_env(ws):
    """[languages.go.modules.env] of .openidea/settings.toml (string values only)."""
    env = {}
    try:
        text = open(os.path.join(ws, ".openidea/settings.toml")).read()
    except OSError:
        return env
    section = None
    for line in text.splitlines():
        s = line.strip()
        if s.startswith("["):
            section = s.strip("[]").strip()
            continue
        m = re.match(r'^([A-Za-z_][A-Za-z0-9_]*)\s*=\s*"((?:[^"\\]|\\.)*)"', s)
        if m and section == "languages.go.modules.env":
            env[m.group(1)] = m.group(2).replace('\\"', '"').replace("\\\\", "\\")
    return env


def start(name, ws, out):
    env = dict(os.environ)
    init = None
    settings = {}
    if name == "jdtls":
        cmd = jdtls_cmd(out)
        init = {"bundles": [], "extendedClientCapabilities": {"classFileContentsSupport": True},
                "settings": JDTLS_SETTINGS}
        settings = JDTLS_SETTINGS
    elif name == "kotlin-lsp":
        home = os.environ.get("KOTLIN_LSP_HOME")
        if not home:
            raise SystemExit("lsp_probe: KOTLIN_LSP_HOME is not set")
        cmd = [os.path.join(home, "bin/intellij-server"), "--stdio"]
    elif name == "gopls":
        cmd = [os.environ.get("GOPLS", "gopls")]
        go_env = settings_env(ws)
        driver = go_env.get("GOPACKAGESDRIVER")
        if driver:
            wrapper = os.path.join(out, "gopackagesdriver-wrapper.sh")
            with open(wrapper, "w") as f:
                f.write("#!/usr/bin/env bash\nexec %s \"$@\" 2>>%s\n" % (shlex_quote(driver),
                                                                       shlex_quote(os.path.join(out, "gopackagesdriver.stderr"))))
            os.chmod(wrapper, 0o755)
            go_env["GOPACKAGESDRIVER"] = wrapper
        elif os.environ.get("GOPLS_PATH_PREPEND"):
            # Zero-touch: no GOPACKAGESDRIVER; gopls finds the global `gopackagesdriver` shim on PATH (as OpenIDEA
            # starts it with ~/.local/bin and /opt/homebrew/bin on the search path).
            env["PATH"] = os.environ["GOPLS_PATH_PREPEND"] + os.pathsep + env.get("PATH", "")
            env.pop("GOPACKAGESDRIVER", None)
        env.update(go_env)
        settings = {"gopls": {"build.env": go_env}}
        init = {"semanticTokens": True}
    elif name == "basedpyright":
        cmd = [os.environ.get("BASEDPYRIGHT", "basedpyright-langserver"), "--stdio"]
    elif name == "java-analyzer":
        cmd = [os.environ.get("JAVA_ANALYZER", "java-analyzer")]
    else:
        raise SystemExit("lsp_probe: unknown server %s" % name)
    s = Server(name, cmd, env, ws, out, settings)
    s.caps = s.request("initialize", {
        "processId": os.getpid(), "rootUri": uri_of(ws), "rootPath": ws,
        "workspaceFolders": [{"uri": uri_of(ws), "name": os.path.basename(ws)}],
        "capabilities": CLIENT_CAPS, "initializationOptions": init, "locale": "en",
    }, timeout=180).get("capabilities", {})
    s.notify("initialized", {})
    if settings:
        s.notify("workspace/didChangeConfiguration", {"settings": settings})
    return s


def shlex_quote(s):
    return "'" + s.replace("'", "'\\''") + "'"


def position(text, at, occurrence=1, offset=1):
    i = -1
    for _ in range(max(1, occurrence)):
        i = text.find(at, i + 1)
        if i < 0:
            raise SystemExit("lsp_probe: %r not found" % at)
    i += offset
    line = text.count("\n", 0, i)
    col = i - (text.rfind("\n", 0, i) + 1)
    return {"line": line, "character": col}


def locations(result):
    if not result:
        return []
    if isinstance(result, dict):
        result = [result]
    return [r.get("targetUri") or r.get("uri") for r in result]


def run(args):
    ws = os.path.realpath(args.workspace)
    out = os.path.realpath(args.out)
    os.makedirs(out, exist_ok=True)
    probes = json.load(open(args.probes))["probes"]
    wanted = [s for s in args.servers.split(",") if s]
    results = []
    for name in wanted:
        mine = [p for p in probes if p["server"] == name]
        if not mine:
            continue
        t0 = time.time()
        try:
            s = start(name, ws, out)
        except Exception as e:  # noqa: BLE001 - report and continue with the next server
            for p in mine:
                results.append((name, p["name"], False, "server did not start: %s" % e))
            continue
        opened = set()
        for p in mine:
            rel = p["file"]
            if rel not in opened:
                text = open(os.path.join(ws, rel)).read()
                s.notify("textDocument/didOpen", {"textDocument": {
                    "uri": uri_of(os.path.join(ws, rel)), "languageId": LANG.get(os.path.splitext(rel)[1], "plaintext"),
                    "version": 1, "text": text}})
                opened.add(rel)
        deadline = t0 + args.ready_s
        for p in mine:
            path = os.path.join(ws, p["file"])
            uri = uri_of(path)
            text = open(path).read()
            if "request" in p:
                # A server request with {"uri": <file>} (e.g. java-analyzer/projectClasspath); its JSON must match.
                want = re.compile(p["expect_json"])
                got = ""
                while True:
                    try:
                        got = json.dumps(s.request(p["request"], {"uri": uri}, timeout=120))
                    except Exception as e:  # noqa: BLE001
                        got = "<error: %s>" % e
                    if want.search(got) or time.time() > deadline:
                        break
                    time.sleep(2)
                bad = p.get("reject_json")
                ok = bool(want.search(got)) and not (bad and re.search(bad, got))
                results.append((name, p["name"], ok, got[:300]))
            elif "at" in p:
                pos = position(text, p["at"], p.get("occurrence", 1), p.get("offset", 1))
                want = re.compile(p["expect"]["uri"])
                got = []
                while True:
                    try:
                        got = locations(s.request("textDocument/definition",
                                                  {"textDocument": {"uri": uri}, "position": pos}, timeout=120))
                    except Exception as e:  # noqa: BLE001
                        got = ["<error: %s>" % e]
                    if any(g and want.search(g) for g in got) or time.time() > deadline:
                        break
                    time.sleep(2)
                ok = any(g and want.search(g) for g in got)
                results.append((name, p["name"], ok, "%s → %s" % (p["at"], got or "[]")))
            else:
                d = p["diagnostics"]
                settle = d.get("settle_s", 8)
                end = time.time() + d.get("wait_s", 90)
                # Settled: no new diagnostics for `settle` seconds (and some were published, unless the server
                # publishes nothing for a clean file).
                while time.time() < end:
                    last = s.diag_time.get(uri, 0)
                    if last and time.time() - last >= settle:
                        break
                    if not last and time.time() - t0 > d.get("none_after_s", 60):
                        break
                    time.sleep(1)
                diags = s.diags.get(uri)
                if diags is None and s.caps.get("diagnosticProvider"):
                    try:
                        r = s.request("textDocument/diagnostic", {"textDocument": {"uri": uri}}, timeout=60)
                        diags = (r or {}).get("items", [])
                    except Exception:  # noqa: BLE001
                        diags = None
                diags = diags or []
                pat = re.compile(d["match"]) if d.get("match") else None
                errors = [x for x in diags if x.get("severity", 1) == 1 and (not pat or pat.search(x.get("message", "")))]
                ok = len(errors) <= d.get("max_errors", 0)
                shown = "; ".join("%d:%s" % (x["range"]["start"]["line"] + 1, x.get("message", "")[:120])
                                  for x in errors[:5])
                results.append((name, p["name"], ok, "%d errors%s" % (len(errors), (": " + shown) if shown else "")))
        s.stop()
    width = max([len(n) + len(m) for n, m, _, _ in results] + [10])
    failed = 0
    for n, m, ok, detail in results:
        failed += 0 if ok else 1
        print("%s  %-*s  %s" % ("PASS" if ok else "FAIL", width + 2, "%s: %s" % (n, m), detail))
    print("%d probes, %d failed" % (len(results), failed))
    with open(os.path.join(out, "results.json"), "w") as f:
        json.dump([{"server": n, "probe": m, "ok": ok, "detail": d} for n, m, ok, d in results], f, indent=1)
    return 1 if failed or not results else 0


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("--workspace", required=True)
    ap.add_argument("--probes", required=True)
    ap.add_argument("--servers", default="jdtls,kotlin-lsp,gopls")
    ap.add_argument("--out", default="/tmp/gd-lsp-probe/out")
    ap.add_argument("--ready-s", type=int, default=240, help="how long definitions are retried while servers import")
    try:
        sys.exit(run(ap.parse_args()))
    except SystemExit:
        raise
    except Exception as e:  # noqa: BLE001
        print("lsp_probe: %s" % e, file=sys.stderr)
        sys.exit(2)


if __name__ == "__main__":
    main()
