# Stability policy

Barbacane follows [semantic versioning](https://semver.org). From 1.0.0, what this page lists keeps working across 1.x releases: a spec, a plugin, an artifact, a script or a dashboard built against 1.x keeps working on a later 1.x, except where this page says otherwise.

Pre-releases (`1.0.0-rc.1` and the like) are outside the promise: anything may change before the release they lead to.

## What is covered

### Specs

- The `x-barbacane-*` extensions and the lifecycle extensions `x-deprecation` and `x-sunset` ([reference](extensions.md)): their names, where they go, and what they mean.
- Each official plugin's configuration, as its `config-schema.json` describes it: field names, types, defaults and meaning.
- What the compiler accepts: a spec and a `barbacane.yaml` that compile with one 1.x release compile with a later one.

A minor release may add extensions, plugin fields, and compiler warnings. It does not turn an accepted spec into an error, except for a security fix (see [Exceptions](#exceptions)).

### Artifacts

A 1.x gateway loads every artifact compiled by a 1.x compiler up to its own version. An artifact compiled by a newer compiler than the gateway may use a format the gateway does not read, and is refused with a message saying to upgrade the gateway. Upgrading the gateway never requires recompiling; only 2.0 may.

The [artifact format](artifact.md) itself is not an interface: read artifacts with `barbacane`, not by unpacking them.

### Plugins

A plugin built against `barbacane-plugin-sdk` 1.x runs on any later 1.x gateway. Covered:

- the host functions, their signatures and results, and the capability names that grant them;
- the `plugin.toml` format, including `[capabilities]` and `[limits]`, the defaults a plugin gets when it declares no limit, and the ceilings the gateway enforces;
- the plugin contract: each request runs in a fresh instance starting from the memory `init(config)` left, and nothing carries from one request to the next; `init` runs once per plugin and config for a module whose state is all in linear memory (every plugin built with the SDK), and for each instance otherwise ([plugin guide](../contributing/plugins.md#instances-and-state));
- the WASI functions a plugin may import ([plugin guide](../contributing/plugins.md#wasi));
- the plugin ABI version, `2` for every 1.x release ([plugin guide](../contributing/plugins.md#abi-version)): the macros embed it, and the compiler and the gateway refuse a plugin built for another;
- the public Rust API of `barbacane-plugin-sdk` and the attributes of `barbacane-plugin-macros`, under semantic versioning. The SDK's data types and enums are `#[non_exhaustive]`, so a minor release may add a field or a variant: build the types with their constructors and give a `match` on the enums a `_` arm.

A minor release may add host functions, capabilities and SDK items.

CI holds the plugin API to this. `cargo-semver-checks` compares the SDK with its last release, and a middleware and a dispatcher written against the 1.0 API (`tests/fixture-plugins/compat-1.0`, which stays unchanged for 1.x) are built with the current SDK and macros and run in a gateway on every change.

### The control plane and the CLI

- The control-plane REST API, as its OpenAPI spec describes it (served at `/openapi`): paths, methods, parameters, request and response fields, status codes, and the problem types it answers with. A minor release may add operations, optional parameters and response fields, so a client ignores fields it does not know. The admin API is single-tenant: one operator token reaches every project; data-plane API keys are scoped to their project.
- The `barbacane` and `barbacane-control` commands and flags ([CLI reference](cli.md)), their exit codes, `barbacane control --output json` and `barbacane validate --format json`. Table and text output are for people and may change.
- The data plane's reserved endpoints ([reference](endpoints.md)) and the admin API: paths and response fields.

### Configuration, metrics and errors

- `BARBACANE_*` environment variables ([reference](configuration.md)): names and meaning.
- Prometheus metrics ([observability](../guide/observability.md#metrics)): names, types and label names. A minor release may add metrics and labels, and label values (a new `outcome`, for one).
- Compiler error and warning codes (`E1xxx`, [CLI reference](cli.md#error-codes)) and the problem types the gateway answers with (`urn:barbacane:error:*`, [list](problem-types.md)): a code keeps its meaning and is not reused.

## What is not covered

- The Rust APIs of every other crate: `barbacane`, `barbacane-compiler`, `barbacane-wasm`, `barbacane-telemetry` and `barbacane-control`. They are published so the binaries can be installed with `cargo install`, not as libraries.
- The Rust API of `barbacane-sigv4`, the AWS Signature Version 4 helper a plugin may build on: a plugin compiles in the version it pins, so a later release changes nothing it runs, and a minor release may change the API.
- The artifact's internal layout, beyond what [Artifacts](#artifacts) promises.
- Log message text, and the fields of log lines other than `timestamp`, `level`, `target`, `message`, `trace_id` and `request_id`.
- Performance characteristics, resource use, and defaults this page does not name.
- Anything the documentation marks as experimental.

## Deprecation

A covered item is deprecated in a minor release, which:

- lists it under **Deprecated** in the [CHANGELOG](https://github.com/barbacane-dev/barbacane/blob/main/CHANGELOG.md), with what to use instead;
- marks it in the documentation;
- has the compiler or the gateway warn when it is used, where they can see it.
- carries `#[deprecated(since, note)]` when it is a Rust item of the plugin SDK or the macros, so a plugin build warns.

A deprecated item may be removed two minor releases later at the earliest: deprecated in 1.2, removed in 1.4 or after. Its removal is listed under **Removed** in the CHANGELOG.

## Security fixes

Security fixes are released for the latest 1.x minor release only. An advisory names the affected versions and the release that fixes them. 0.12 receives security fixes until 1.0.0 is released, except for the vulnerabilities of these advisories, fixed in 1.0 only. Every 0.12 release is affected by them; the fix is to upgrade to 1.0.

- [GHSA-qjxf-8649-g945](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qjxf-8649-g945)
- [GHSA-3gg7-v963-722q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-3gg7-v963-722q)
- [GHSA-mh62-mxvg-2jqc](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mh62-mxvg-2jqc)
- [GHSA-q2f3-73vf-rjp4](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-q2f3-73vf-rjp4)
- [GHSA-jcq4-h44p-58m5](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-jcq4-h44p-58m5)
- [GHSA-5rhc-w38c-cx9p](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5rhc-w38c-cx9p)
- [GHSA-j9hp-jw55-g24h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-j9hp-jw55-g24h)
- [GHSA-x65g-3f9f-xm3j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-x65g-3f9f-xm3j)
- [GHSA-ccf5-36r8-2f73](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-ccf5-36r8-2f73)
- [GHSA-x3jq-h7x5-rgc2](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-x3jq-h7x5-rgc2)
- [GHSA-pwjr-3hq2-qx9c](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-pwjr-3hq2-qx9c)
- [GHSA-f68q-v5h3-xm5r](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-f68q-v5h3-xm5r)
- [GHSA-gq38-frcm-29jm](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-gq38-frcm-29jm)
- [GHSA-jf28-2pp6-4v74](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-jf28-2pp6-4v74)
- [GHSA-6f8p-g4x9-gcg6](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-6f8p-g4x9-gcg6)
- [GHSA-pg33-vp2j-ph3q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-pg33-vp2j-ph3q)
- [GHSA-c66g-67w6-rjh3](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c66g-67w6-rjh3)
- [GHSA-67wr-365p-2h2h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-67wr-365p-2h2h)
- [GHSA-6pwm-h92w-f6wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-6pwm-h92w-f6wp)
- [GHSA-wm5c-mwfg-xqc5](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-wm5c-mwfg-xqc5)
- [GHSA-j49x-62w6-4fxc](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-j49x-62w6-4fxc)
- [GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37)
- [GHSA-4fqm-wx6g-mh6v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-4fqm-wx6g-mh6v)
- [GHSA-cvwm-578m-cm5x](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cvwm-578m-cm5x)
- [GHSA-88jc-f29m-97wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-88jc-f29m-97wp)
- [GHSA-mx34-f547-2vv9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mx34-f547-2vv9)
- [GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g)
- [GHSA-9qgp-xh7p-qhm3](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-9qgp-xh7p-qhm3)
- [GHSA-7rg6-pxcw-rg3q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7rg6-pxcw-rg3q)
- [GHSA-c6w5-r37p-c7qr](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c6w5-r37p-c7qr)
- [GHSA-8gvm-jw4v-ph5f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-8gvm-jw4v-ph5f)
- [GHSA-7fc4-4x8g-76q8](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7fc4-4x8g-76q8)
- [GHSA-5f7g-jf26-v583](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5f7g-jf26-v583)
- [GHSA-7g76-p75w-qw77](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7g76-p75w-qw77)
- [GHSA-5x95-rqrf-qx4r](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5x95-rqrf-qx4r)
- [GHSA-q53c-vjv4-pm54](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-q53c-vjv4-pm54)
- [GHSA-qgc6-f488-hm32](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qgc6-f488-hm32)
- [GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j)
- [GHSA-58w5-gx6v-fx8q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-58w5-gx6v-fx8q)
- [GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9)
- [GHSA-qhx3-m732-qm49](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qhx3-m732-qm49)
- [GHSA-c23x-g2cp-ff5v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c23x-g2cp-ff5v)
- [GHSA-c3v7-4ch6-v78m](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c3v7-4ch6-v78m)
- [GHSA-xhhr-gp2x-234j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-xhhr-gp2x-234j)
- [GHSA-vp4x-q6vv-m42h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-vp4x-q6vv-m42h)

## Exceptions

A minor or patch release may break something covered here when that is the only way to fix a security vulnerability, or when the documented behaviour contradicts what the gateway was built to enforce (a validation that let through what the spec forbids, for one). Such a change is listed in the CHANGELOG with the reason and what to do.
