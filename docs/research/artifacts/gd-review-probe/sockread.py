import socket, threading, time, os, sys
def run(sndbuf):
    a, b = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    if sndbuf: a.setsockopt(socket.SOL_SOCKET, socket.SO_SNDBUF, sndbuf)
    data = b'x' * (256*1024)
    t = threading.Thread(target=lambda: a.sendall(data)); t.start()
    time.sleep(0.05)
    sizes = []; got = 0; t0 = time.perf_counter()
    while got < len(data):
        n = len(b.recv(1<<20)); sizes.append(n); got += n
    dt = (time.perf_counter()-t0)*1000
    t.join()
    print(f"sndbuf={sndbuf} reads={len(sizes)} first={sizes[:3]} max={max(sizes)} ms={dt:.2f}")
run(0); run(1<<20)
