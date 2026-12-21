# Released artifacts

One directory per artifact format, `v<format>/`, holding `.bca` files compiled
by a released compiler and the spec each was compiled from. They are never
rebuilt: `crates/barbacane-test/tests/artifact_corpus.rs` loads every one with
`barbacane check`, which is how a 1.x gateway keeps loading what any earlier
1.x compiler produced.

| Format | Compiled by | Artifact | Spec |
|--------|-------------|----------|------|
| 10 | 1.0.0 (plugin ABI 2) | `v10/items.bca`, unsigned; `v10/items-ed25519.bca` and `v10/items-ml-dsa-87.bca`, signed | `v10/api.yaml`, with the `mock` dispatcher |

A signed artifact `<name>.bca` has its public key beside it, `<name>.pubkey`, as
`barbacane key public` prints it; the test checks the signature against it.
The private keys are not kept: recompiling a signed artifact takes a new key
and replaces the `.pubkey` file.

Artifacts compiled by the 1.0.0 release candidates are not in it: pre-releases
are outside the stability policy.

A release that changes the format adds a directory with an artifact from its
compiler.
