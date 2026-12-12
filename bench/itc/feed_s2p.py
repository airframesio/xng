"""Feed a 96 kS/s cf32 baseband file to itcmon's s2p receiver the way its
mcr front end does (UDP datagrams of at most 511 complex float32 with a
4-byte header: flag, 0, sequence big-endian; sequence 0 starts a burst,
flag bit 0 marks its last datagram), and collect the packets s2p publishes
on ZeroMQ. Usage: feed_s2p.py file.cf32 udp_port mode(window|gate) scale [arg]
For window, arg is the window length in samples. For gate, arg is a second
file to find the bursts in (the clean recording, when the fed file has noise
added); a negative scale is then used as it is, without normalizing, so the
burst level stays the same at every noise level."""
import sys, socket, struct, time, numpy as np, zmq
path, port, mode, scale = sys.argv[1], int(sys.argv[2]), sys.argv[3], float(sys.argv[4])
x = np.fromfile(path, dtype='<f4').reshape(-1, 2)
c = (x[:, 0] + 1j * x[:, 1])
c = c * -scale if scale < 0 else c / np.sqrt(np.mean(np.abs(c) ** 2)) * scale
ctx = zmq.Context(); sub = ctx.socket(zmq.SUB); sub.connect(f"tcp://127.0.0.1:{port+1000}")
sub.setsockopt(zmq.SUBSCRIBE, b""); sub.setsockopt(zmq.RCVTIMEO, 50)
time.sleep(1.0)
s = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
segs = []
if mode == 'window':
    W, H = int(sys.argv[5]) if len(sys.argv) > 5 else 12000, 4000
    for a in range(0, len(c), H): segs.append((a, min(len(c), a + W)))
elif mode == 'whole':
    segs.append((0, len(c)))
else:  # energy gate: runs above threshold, with margins
    g = c
    if len(sys.argv) > 5:
        g = np.fromfile(sys.argv[5], dtype='<f4').reshape(-1, 2)
        g = g[:, 0] + 1j * g[:, 1]
    p = np.convolve(np.abs(g) ** 2, np.ones(96) / 96, 'same')
    on = p > np.median(p) * 4
    idx = np.flatnonzero(np.diff(on.astype(int)))
    edges = [0] + list(idx) + [len(c)]
    cur = None
    for a, b in zip(edges[:-1], edges[1:]):
        if on[min(a + 1, len(c) - 1)]:
            a2, b2 = max(0, a - 300), min(len(c), b + 300)
            if cur and a2 <= cur[1] + 200: cur = (cur[0], b2)
            else:
                if cur: segs.append(cur)
                cur = (a2, b2)
    if cur: segs.append(cur)
got = []
def drain():
    while True:
        try: got.append(sub.recv())
        except zmq.Again: return
for a, b in segs:
    seq = 0
    for off in range(a, b, 511):
        blk = c[off:min(b, off + 511)]
        last = off + 511 >= b
        d = np.column_stack([blk.real, blk.imag]).astype('<f4').tobytes()
        s.sendto(struct.pack('>BBH', 1 if last else 0, 0, seq) + d, ('127.0.0.1', port))
        seq += 1
        time.sleep(len(blk) / 96000 * 1.2)
    drain()
time.sleep(1.0); drain()
uniq = {}
for m in got:
    if len(m) >= 5 and m[0] == 0x49: uniq.setdefault((m[3], m[5:].hex()), 0); uniq[(m[3], m[5:].hex())] += 1
for (t, h), n in sorted(uniq.items()): print('%02x %s x%d' % (t, h, n))
print(f"segments {len(segs)}, messages {len(got)}, distinct {len(uniq)}", file=sys.stderr)
