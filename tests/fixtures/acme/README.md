# ACME test CA

`pebble.minica.pem` is the root that the HTTPS certificate of
[Pebble](https://github.com/letsencrypt/pebble)'s ACME directory chains to, as
the `ghcr.io/letsencrypt/pebble:2.10.3` image ships it (`/test/certs/pebble.minica.pem`).
The gateway trusts it through `--acme-directory-ca` in the ACME integration
test (`crates/barbacane-test/tests/listener_tls.rs`). It is a test certificate
whose key is public: never trust it outside tests.
