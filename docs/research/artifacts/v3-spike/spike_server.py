#!/usr/bin/env python3
"""WP19 spike: Unix-socket server in ~/.cache/gleisdreieck/run (docs/reports/v3-spike.md).

Each connection starts with one control line, read byte by byte so no later data is consumed:
  MODE echo             echo everything
  MODE sink             read and discard everything
  MODE silent           never read or write again (the client's writes fill the socket buffer)
  MODE close-after <ms> close the connection after <ms>
Usage: spike_server.py --sock PATH [--alias PATH] [--pidfile PATH]
"""
import argparse, os, socket, stat, sys, threading, time


def harden_dir(d):
    os.makedirs(d, mode=0o700, exist_ok=True)
    st = os.lstat(d)
    if not stat.S_ISDIR(st.st_mode) or st.st_uid != os.getuid():
        sys.exit(f"unsafe dir {d}")
    os.chmod(d, 0o700)


def control_line(c):
    line = b""
    while not line.endswith(b"\n") and len(line) < 256:
        b = c.recv(1)
        if not b:
            return None
        line += b
    return line.decode().strip()


def serve_conn(c):
    try:
        line = control_line(c)
        if line is None:
            return
        parts = line.split()
        mode = parts[1] if len(parts) > 1 else "echo"
        if mode == "echo":
            while True:
                b = c.recv(1 << 20)
                if not b:
                    return
                c.sendall(b)
        elif mode == "sink":
            while c.recv(1 << 20):
                pass
        elif mode == "silent":
            while True:
                time.sleep(3600)
        elif mode == "close-after":
            time.sleep(int(parts[2]) / 1000.0)
            c.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass
    finally:
        c.close()


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--sock", required=True)
    ap.add_argument("--alias")
    ap.add_argument("--pidfile")
    a = ap.parse_args()
    sock = os.path.expanduser(a.sock)
    harden_dir(os.path.dirname(sock))
    tmp = sock + ".t"
    for p in (tmp, sock):
        try:
            os.unlink(p)
        except FileNotFoundError:
            pass
    old = os.umask(0o177)
    s = socket.socket(socket.AF_UNIX)
    s.bind(tmp)
    os.umask(old)
    os.rename(tmp, sock)
    s.listen(64)
    if a.alias:
        alias = os.path.expanduser(a.alias)
        try:
            os.unlink(alias)
        except FileNotFoundError:
            pass
        os.symlink(os.path.basename(sock), alias)
    if a.pidfile:
        with open(a.pidfile, "w") as f:
            f.write(str(os.getpid()))
    while True:
        c, _ = s.accept()
        threading.Thread(target=serve_conn, args=(c,), daemon=True).start()


if __name__ == "__main__":
    main()
