# tus-check

Checks VaultDB's resumable uploads (`/uploads`, the tus 1.0 protocol, D24)
with the official tus clients, rather than only VaultDB's own reading of the
protocol. Each script uploads to a running `vaultdb serve`, interrupts an
upload, resumes it from its URL in a new client, checks that the file in the
vault is byte-identical, and checks that a conflicting upload is refused
when it is created.

Use a scratch vault: the scripts write into `assets/`.

```sh
mkdir -p /tmp/v/assets && echo '# Home' > /tmp/v/Home.md
vaultdb -C /tmp/v serve --port 8766 &
head -c 200000000 /dev/urandom > /tmp/py.bin
head -c 50000000 /dev/urandom > /tmp/js.bin

# Python: tuspy
uv run --no-project --with tuspy python -I tools/tus-check/tus_py.py 8766 /tmp/v /tmp/py.bin

# JavaScript: tus-js-client, installed in a folder of its own
mkdir -p /tmp/tusjs && (cd /tmp/tusjs && npm init -y >/dev/null && npm install tus-js-client)
node tools/tus-check/tus_js.cjs /tmp/tusjs 8766 /tmp/v /tmp/js.bin
```

Results (2026-12-15, release build, tuspy and tus-js-client 4.3.1):

- tuspy: 190 MB in 16 MB chunks in 0.56 s, identical; stopped after three
  8 MB chunks, a new client resumed at exactly 25,165,824 bytes; a wrong
  `expected_revision` was refused at creation (412).
- tus-js-client: aborted after 20 MB of 50 MB, the server reported
  20,971,520; resumed from the upload URL and committed, identical;
  `GET /uploads/<id>` gave the commit's result; an upload to a path that is
  taken was refused at creation.
