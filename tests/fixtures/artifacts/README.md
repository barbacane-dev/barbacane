# Released artifacts

One directory per artifact format, `v<format>/`, holding `.bca` files compiled
by a released compiler and the spec each was compiled from. They are never
rebuilt: `crates/barbacane-test/tests/artifact_corpus.rs` loads every one with
`barbacane check`, which is how a 1.x gateway keeps loading what any earlier
1.x compiler produced.

| Format | Compiled by | Artifact | Spec |
|--------|-------------|----------|------|
| 10 | the 1.0.0 development build (plugin ABI 2); the 1.0.0 release recompiles them | `v10/items.bca`, unsigned; `v10/items-ed25519.bca` and `v10/items-ml-dsa-87.bca`, signed | `v10/api.yaml`, with the `mock` dispatcher |

A signed artifact `<name>.bca` has its public key beside it, `<name>.pubkey`, as
`barbacane key public` prints it; the test checks the signature against it.
The private keys are not kept: recompiling a signed artifact takes a new key
and replaces the `.pubkey` file.

Artifacts compiled by the 1.0.0 release candidates are not in it: they bundle
plugins built for plugin ABI 1, which this gateway refuses.

A release that changes the format adds a directory with an artifact from its
compiler.
