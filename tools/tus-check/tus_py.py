"""Drive VaultDB's tus endpoint with the official Python client (tuspy)."""
import hashlib, sys, time
from pathlib import Path
from tusclient import client

port, vault, src = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3])
token = (vault / ".vaultdb/server.token").read_text().strip()
endpoint = f"http://127.0.0.1:{port}/uploads"
headers = {"Authorization": f"Bearer {token}"}
sha = lambda p: hashlib.sha256(p.read_bytes()).hexdigest()

# 1. A whole upload in 16 MB chunks.
c = client.TusClient(endpoint, headers=headers)
t = time.time()
up = c.uploader(str(src), chunk_size=16 << 20, metadata={"path": "assets/py.bin"})
up.upload()
print(f"whole: {src.stat().st_size >> 20} MB in {time.time() - t:.2f}s, url {up.url}")
assert sha(vault / "assets/py.bin") == sha(src), "content differs"

# 2. Interrupted after 3 chunks of 8 MB; a new client resumes from the URL.
up = c.uploader(str(src), chunk_size=8 << 20, metadata={"path": "assets/py2.bin"})
for _ in range(3):
    up.upload_chunk()
url = up.url
c2 = client.TusClient(endpoint, headers=headers)
up2 = c2.uploader(str(src), chunk_size=8 << 20, url=url)
print(f"resumed at offset {up2.offset} (expected {3 * (8 << 20)})")
assert up2.offset == 3 * (8 << 20)
up2.upload()
assert sha(vault / "assets/py2.bin") == sha(src), "resumed content differs"
print("resumed upload identical")

# 3. Replacing needs the revision: a wrong one is refused at creation.
try:
    c.uploader(str(src), chunk_size=16 << 20,
               metadata={"path": "assets/py.bin", "expected_revision": "blake3:00"}).upload()
    raise SystemExit("a wrong expected_revision was accepted")
except Exception as e:
    print(f"wrong revision refused: {type(e).__name__}: {str(e)[:120]}")
