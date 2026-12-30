# Licensing

Barbacane is dual-licensed:

| License | When it applies |
|---------|----------------|
| [GNU Affero General Public License v3](LICENSE) (AGPLv3) | Default for everyone |
| [Commercial License](COMMERCIAL-LICENSE) | When you cannot or do not want to comply with AGPLv3 |
| [MIT](crates/barbacane-plugin-sdk/LICENSE-MIT) or [Apache-2.0](crates/barbacane-plugin-sdk/LICENSE-APACHE), at your option | `barbacane-plugin-sdk`, `barbacane-plugin-macros` and `barbacane-sigv4`, the crates a plugin builds on: see [Plugins](#plugins) |

---

## Which license do I need?

### You can use the AGPLv3 if…

- You use Barbacane internally and never expose it as a service to third parties.
- You run it as a public service **and** you publish the complete corresponding source code of your modified version under the AGPLv3.
- You are building open-source software that is itself released under an AGPLv3-compatible license.

The AGPLv3 is a copyleft license: if you run a modified version of Barbacane over a network, you must make your modifications available to users under the same license.

### You need a Commercial License if…

- You want to offer Barbacane (or a product built on it) as a hosted/managed service without publishing your source modifications.
- You cannot comply with the copyleft requirements of the AGPLv3 for business or legal reasons.

Writing a plugin, selling it or keeping it private needs no Commercial License: see [Plugins](#plugins).

---

## Commercial License — Free Tier

A commercial license is **free of charge** for:

- **Small startups** — annual revenue (ARR) ≤ €1 M *and* ≤ 10 employees.
- **Non-profits, academic institutions, and open-source projects** whose output is itself open-source.

See [COMMERCIAL-LICENSE](COMMERCIAL-LICENSE) for the full terms.

---

## Commercial License — Paid Tier

Larger organisations that do not qualify for the Free Tier must purchase a
commercial license.  Pricing and enterprise agreements are available at
**https://barbacane.dev/pricing** or by emailing **contact@barbacane.dev**.

---

## Plugins

`barbacane-plugin-sdk`, `barbacane-plugin-macros` and `barbacane-sigv4`, the
crates a plugin builds on, are licensed under the
[MIT License](crates/barbacane-plugin-sdk/LICENSE-MIT) or the
[Apache License 2.0](crates/barbacane-plugin-sdk/LICENSE-APACHE), at your
option.

A plugin you write may be under any license, open source or proprietary: you
may sell it or keep it private. The AGPLv3 text in this repository includes an
additional permission for plugins: a WebAssembly module that interacts with
Barbacane only through its plugin interface does not become subject to the
AGPLv3 by running in Barbacane, whether you run Barbacane under the AGPLv3 or
the Commercial License. See the end of [LICENSE](LICENSE) for the exact
wording.

The official plugins in `plugins/` are licensed under the AGPLv3, and so is
code copied from them.

---

## Third-Party Components

Barbacane's binaries, images and plugins include third-party crates, each under
its own license: Apache-2.0, MIT, BSD, ISC and the other licenses
[`deny.toml`](deny.toml) allows. Every release publishes their license texts and
copyright notices as `THIRD-PARTY-LICENSES.txt`, and each image holds the file
for its own contents in `/usr/share/doc/barbacane/`, next to `LICENSE`.
`scripts/third-party-licenses.sh` writes the file.

---

## OpenSSL Exception

Barbacane's cryptography comes from AWS-LC, a library built on code from
BoringSSL and OpenSSL, through `aws-lc-rs`: rustls uses it for TLS, and
Barbacane calls it directly for artifact signatures, JWT verification and
the random bytes plugins get. The released
binaries and images link `aws-lc-sys`, under ISC, Apache-2.0, MIT and
BSD-3-Clause. A [FIPS build](docs/guide/fips.md), which you build yourself and
no release ships, links `aws-lc-fips-sys` in its place, which also includes code
under the OpenSSL and SSLeay licenses.

The AGPLv3 text in this repository includes an additional permission (OpenSSL
exception) to link Barbacane with the OpenSSL library, including modified
versions of it, and to distribute the combined work. See the end of
[LICENSE](LICENSE) for the exact wording.

---

## Contributions

A contribution is accepted when its author agrees that it may be distributed under the Commercial License as well as the AGPLv3: see [Commercial License consent](CONTRIBUTING.md#commercial-license-consent). Contributions to the MIT or Apache-2.0 crates need no such agreement.

---

## Questions?

If you are unsure which license applies to your use case, reach out at
**contact@barbacane.dev** — we are happy to help.
