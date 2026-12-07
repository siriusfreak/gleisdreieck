import os, sys, socket, time, signal, subprocess

SOCK = "/tmp/gd-daemon-probe/d.sock"

def daemon_main(detach_session, close_stdio):
    # launched as: probe.py launcher <setsid> <closeio>
    pid = os.fork()
    if pid == 0:
        if detach_session:
            os.setsid()
            if os.fork() > 0:
                os._exit(0)
        if close_stdio:
            fd = os.open(os.devnull, os.O_RDWR)
            for t in (0, 1, 2):
                os.dup2(fd, t)
        try: os.unlink(SOCK)
        except FileNotFoundError: pass
        s = socket.socket(socket.AF_UNIX); s.bind(SOCK); s.listen(8)
        while True:
            c, _ = s.accept()
            while True:
                b = c.recv(65536)
                if not b: break
                c.sendall(b)
            c.close()
    # launcher: wait for socket, then exit
    for _ in range(200):
        if os.path.exists(SOCK): break
        time.sleep(0.01)
    print("launcher: socket ready", flush=True)
    os._exit(0)

def host(detach, closeio):
    try: os.unlink(SOCK)
    except FileNotFoundError: pass
    # emulate host: own process group, piped stdio
    p = subprocess.Popen([sys.executable, "-I", __file__, "launcher", str(int(detach)), str(int(closeio))],
                         stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.PIPE, process_group=0)
    # emulate try_wait_process: when leader exits, kill(-pid, SIGKILL)
    while p.poll() is None: time.sleep(0.01)
    try: os.kill(-p.pid, signal.SIGKILL)
    except ProcessLookupError: pass
    # does stdout reach EOF (host reader thread join)?
    import threading
    out = {}
    t = threading.Thread(target=lambda: out.setdefault("o", p.stdout.read()), daemon=True); t.start(); t.join(2)
    eof = not t.is_alive()
    time.sleep(0.2)
    alive = False
    try:
        c = socket.socket(socket.AF_UNIX); c.connect(SOCK); alive = True
        # latency
        N = 2000; payload = b"x"*200
        t0 = time.perf_counter()
        for _ in range(N):
            c.sendall(payload); got = 0
            while got < len(payload): got += len(c.recv(65536))
        dt = (time.perf_counter()-t0)/N*1e6
        c.close()
    except OSError as e:
        dt = None
    print(f"detach={detach} closeio={closeio}: stdout_EOF_within_2s={eof} daemon_alive_after_group_SIGKILL={alive} rtt_us={dt and round(dt,1)}")
    # cleanup daemon
    subprocess.run(["pkill", "-f", "probe.py launcher"], check=False)

if __name__ == "__main__":
    if sys.argv[1] == "launcher":
        daemon_main(sys.argv[2] == "1", sys.argv[3] == "1")
    else:
        for d, c in [(True, True), (True, False), (False, True)]:
            host(d, c)
