#!/usr/bin/env python3
# 独立実装(srptools)をクライアントにしてHAPペアリングと暗号化を確認する
# 要: pip install srptools cryptography / 事前に airplay-rs probe を起動
import os, plistlib, http.server, threading, time, socket, struct, hashlib, binascii
from srptools import SRPContext, SRPClientSession, constants
from cryptography.hazmat.primitives import hashes
from cryptography.hazmat.primitives.kdf.hkdf import HKDF
from cryptography.hazmat.primitives.ciphers.aead import ChaCha20Poly1305

def tlv(items):
    return b"".join(bytes([t, len(v[i:i+255])]) + v[i:i+255] for t, v in items for i in range(0, len(v), 255))

def untlv(d):
    out = {}
    while d:
        t, n = d[0], d[1]
        out[t] = out.get(t, b"") + d[2:2+n]
        d = d[2+n:]
    return out

def response(read):
    head = b""
    while not head.endswith(b"\r\n\r\n"):
        head += read(1)
    n = int(head.split(b"Content-Length: ")[1].split(b"\r\n")[0])
    return head, read(n)

def request(line, body=b""):
    return f"{line} RTSP/1.0\r\nCSeq: 1\r\nContent-Length: {len(body)}\r\n\r\n".encode() + body

s = socket.create_connection(("127.0.0.1", 7000), 10)
f = s.makefile("rb")
s.sendall(request("POST /pair-setup", tlv([(0, b"\0"), (6, b"\1"), (19, b"\x10")])))
m2 = untlv(response(f.read)[1])
ctx = SRPContext("Pair-Setup", "3939", prime=constants.PRIME_3072,
                 generator=constants.PRIME_3072_GEN, hash_func=hashlib.sha512)
c = SRPClientSession(ctx)
c.process(binascii.hexlify(m2[3]).decode(), binascii.hexlify(m2[2]).decode())
s.sendall(request("POST /pair-setup", tlv([(6, b"\3"), (3, binascii.unhexlify(c.public)),
                                           (4, binascii.unhexlify(c.key_proof))])))
m4 = untlv(response(f.read)[1])
assert m4[6] == b"\4" and c.verify_proof(m4[4]), "server proof"

key = binascii.unhexlify(c.key)
def derive(info):
    return ChaCha20Poly1305(HKDF(hashes.SHA512(), 32, b"Control-Salt", info).derive(key))
tx, rx = derive(b"Control-Write-Encryption-Key"), derive(b"Control-Read-Encryption-Key")
nonce = lambda i: bytes(4) + struct.pack("<Q", i)

plain = request("GET /info")
size = struct.pack("<H", len(plain))
s.sendall(size + tx.encrypt(nonce(0), plain, size))
buf, i = b"", 0
def read(n):
    global buf, i
    while len(buf) < n:
        size = f.read(2)
        data = f.read(struct.unpack("<H", size)[0] + 16)
        buf += rx.decrypt(nonce(i), data, size)
        i += 1
    out, buf = buf[:n], buf[n:]
    return out
head, body = response(read)
assert head.startswith(b"RTSP/1.0 200") and body.startswith(b"bplist00")

# 暗号化通信の上で SETUP と /play
hits = []
class H(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        hits.append(self.path); self.send_response(404); self.end_headers()
    def log_message(self, *a): pass
web = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
threading.Thread(target=web.serve_forever, daemon=True).start()
sent = 1
def call(line, body=b""):
    global sent
    plain = request(line, body)
    for i in range(0, len(plain), 1024):
        chunk = plain[i:i+1024]; size = struct.pack("<H", len(chunk))
        s.sendall(size + tx.encrypt(nonce(sent), chunk, size)); sent += 1
    return response(read)
head, body = call("SETUP rtsp://x/1", plistlib.dumps({"timingProtocol": "NTP"}, fmt=plistlib.FMT_BINARY))
assert plistlib.loads(body)["eventPort"] > 0
url = f"http://127.0.0.1:{web.server_port}/t.m3u8"
head, _ = call("POST /play", plistlib.dumps({"Content-Location": url}, fmt=plistlib.FMT_BINARY))
assert b" 200 " in head, head
for _ in range(50):
    if hits: break
    time.sleep(0.1)
assert "/t.m3u8" in hits, "player did not fetch the URL"
assert b" 200 " in call("POST /stop")[0]

# 音声: SETUP → 暗号化ALACをUDP送信 → 出力PCMを一致確認
shk = os.urandom(32)
head, body = call("SETUP rtsp://x/1", plistlib.dumps({"streams": [
    {"type": 96, "ct": 2, "spf": 352, "shk": shk}]}, fmt=plistlib.FMT_BINARY))
assert b" 200 " in head, head
port = plistlib.loads(body)["streams"][0]["dataPort"]

def alac_verbatim(samples):
    bits = "001" + "0"*4 + "0"*12 + "0" + "00" + "1"
    bits += "".join(format(v & 0xffff, "016b") for v in samples) + "111"
    bits += "0" * (-len(bits) % 8)
    return int(bits, 2).to_bytes(len(bits)//8, "big")

udp = socket.socket(socket.AF_INET, socket.SOCK_DGRAM)
aead, expected = ChaCha20Poly1305(shk), b""
for seq in range(40):
    pcm = [(seq*100 + i) % 3000 for i in range(704)]
    expected += struct.pack("<704h", *pcm)
    hdr = struct.pack(">BBHII", 0x80, 0x60, seq, seq*352, 1)
    n8 = struct.pack("<Q", seq)
    udp.sendto(hdr + aead.encrypt(bytes(4)+n8, alac_verbatim(pcm), hdr[4:]) + n8, ("127.0.0.1", port))
    time.sleep(0.008)
time.sleep(0.5)
assert b" 200 " in call("TEARDOWN rtsp://x/1")[0]
out = os.environ.get("PCM_OUT")
if out:
    got = open(out, "rb").read()
    assert got == expected, (len(got), len(expected))
    print("audio PCM match")

# 未ペアリングの接続は拒否される
p = socket.create_connection(("127.0.0.1", 7000), 10)
p.sendall(request("POST /play", b"Content-Location: " + url.encode()))
assert b" 470 " in response(p.makefile("rb").read)[0]
print("interop OK")
