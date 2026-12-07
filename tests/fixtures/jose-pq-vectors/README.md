# JOSE post-quantum test vectors

Test vectors for ML-DSA signatures in JOSE (RFC 9964), from [barbacane-dev/jose-pq-vectors](https://github.com/barbacane-dev/jose-pq-vectors) at commit `116bc81`, dedicated to the public domain (CC0 1.0). The files are unchanged copies of `vectors/ml-dsa-44.json`, `vectors/ml-dsa-65.json`, `vectors/ml-dsa-87.json` and `vectors/interop/authentik-2026.11.0.json`.

Each `verify` test is a compact JWS, a public JWK and the expected outcome, `valid` or `invalid`. The repository's README describes every case. The host's signature verification (`barbacane-wasm`) and the `jwt-auth` plugin through the gateway (`barbacane-test`) run them.
