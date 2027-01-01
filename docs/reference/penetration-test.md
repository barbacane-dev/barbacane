# Penetration test

Barbacane 1.0 was penetration tested in-house before its release. This page describes how, what was found, what was fixed, and what the test does not cover. It is not an independent audit.

## Summary

- **Target:** the published container images and plugins of each release, configured as the documentation says.
- **When:** from 10 to 23 December 2026, against 1.0.0-rc.7 to 1.0.0-rc.13, and since then against every release.
- **Findings:** 83, scored with CVSS 4.0: 1 critical, 6 high, 20 medium and 56 low.
- **Fixed:** 80: 72 before 1.0.0 and 8 in 1.1.0, published in 29 security advisories. The other 3 are deployment constraints, documented in the guides.
- **At release:** 1.0.0 and 1.0.1 each passed all 2,284 test cases the campaign then held, and 7 more failed as expected: those of the two deployment constraints then known. 1.1.0 passed all 2,740, and 8 failed as expected: those of the three deployment constraints.

## Method

### Target

The campaign attacks a release as users run it: the published images, the plugins of the release, an artifact signed by the compiler and checked against a pinned public key, and the web application firewall with the OWASP Core Rule Set. Around the gateway:

- **Upstreams that report how they read each request:** nginx, Express, Apache Tomcat and Flask, each serving routes that mirror the gateway's open and closed operations, and an upstream that answers with the exact bytes it received.
- **Identity and policy services:** an OpenID Connect and OAuth 2.0 provider the tests control (broken, slow and hostile key sets, scripted introspection answers), OpenLDAP and Open Policy Agent.
- **The rest of a deployment:** a proxy in front of the gateway, a DNS server whose answers change between lookups, message brokers that accept a connection and stay silent, TLS listeners, and a control plane with connected data planes.

### Tests

Every attack is an automated test that asserts the safe behaviour, so a failing test is a finding. Most tests compare two readings of the same request: the gateway admits a request after validating it, and the test checks that each upstream reads what the gateway validated, the same path, parameters and body. A request that the gateway validates one way and an application reads another is the most common class of finding.

The scenarios come from four sources:

- **Other products' vulnerabilities:** 345 scenarios from vulnerabilities published for other gateways, proxies and HTTP stacks (among them Envoy, Istio, Pingora, Kong, Apache APISIX, Spring Cloud Gateway, Tyk, KrakenD, Traefik, nginx, HAProxy, Apache httpd, Varnish, and the Go, Node.js and Rust HTTP stacks) and from published research on request smuggling, web cache poisoning and parser differentials. Each scenario was turned into a test (242), judged not to apply to Barbacane's design with a written reason (75), or kept as a deployment consideration (28).
- **The product's surface:** an inventory of 408 items: listeners and protocols, endpoints outside the spec, request-handling stages, official plugins, spec extensions, CLI commands, configuration, the control plane and connected mode, the plugin host, artifacts, observability outputs and the build. The campaign tests 324 of them, and Barbacane's own test suite covers 59 more.
- **Reading the code:** 13 findings came from reading the code during the campaign, and have no test.
- **Variants of each fix:** after a fix, generated cases check more than the request that found it: path spellings built from escape pieces, the same stalled connections on every listener, and requests abandoned while in flight.

The campaign's tests and test environment are not published: they hold working attacks on earlier releases.

### Severity and disclosure

Each finding was scored with CVSS 4.0, fixed in a release candidate, and published as a [GitHub security advisory](https://github.com/barbacane-dev/barbacane/security/advisories) with the release that fixed it. Low-severity findings fixed in the same release share one advisory. The test that found a finding stays in the campaign, so every later release is checked against it.

The gate for 1.0.0 was no high or critical finding open. 1.0.0 shipped with no finding open but the two deployment constraints, and 1.1.0 with none but the three.

## Results

| Fixed in | Findings | Critical | High | Medium | Low | Advisories |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| 1.0.0-rc.8 | 9 | 0 | 1 | 3 | 5 | [GHSA-67wr-365p-2h2h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-67wr-365p-2h2h), [GHSA-6pwm-h92w-f6wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-6pwm-h92w-f6wp), [GHSA-j49x-62w6-4fxc](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-j49x-62w6-4fxc), [GHSA-wm5c-mwfg-xqc5](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-wm5c-mwfg-xqc5), [GHSA-mw68-wmhw-jm37](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mw68-wmhw-jm37) |
| 1.0.0-rc.9 | 12 | 0 | 0 | 6 | 6 | [GHSA-4fqm-wx6g-mh6v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-4fqm-wx6g-mh6v), [GHSA-cvwm-578m-cm5x](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-cvwm-578m-cm5x), [GHSA-88jc-f29m-97wp](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-88jc-f29m-97wp), [GHSA-mx34-f547-2vv9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mx34-f547-2vv9), [GHSA-hqvj-8px9-w43g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-hqvj-8px9-w43g) |
| 1.0.0-rc.10 | 37 | 0 | 2 | 10 | 25 | [GHSA-9qgp-xh7p-qhm3](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-9qgp-xh7p-qhm3), [GHSA-7rg6-pxcw-rg3q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7rg6-pxcw-rg3q), [GHSA-c6w5-r37p-c7qr](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c6w5-r37p-c7qr), [GHSA-8gvm-jw4v-ph5f](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-8gvm-jw4v-ph5f), [GHSA-7fc4-4x8g-76q8](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7fc4-4x8g-76q8), [GHSA-5f7g-jf26-v583](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5f7g-jf26-v583), [GHSA-7g76-p75w-qw77](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-7g76-p75w-qw77), [GHSA-5x95-rqrf-qx4r](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-5x95-rqrf-qx4r), [GHSA-q53c-vjv4-pm54](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-q53c-vjv4-pm54), [GHSA-qgc6-f488-hm32](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qgc6-f488-hm32), [GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j) |
| 1.0.0-rc.11 | 2 | 0 | 1 | 0 | 1 | [GHSA-58w5-gx6v-fx8q](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-58w5-gx6v-fx8q), [GHSA-mhhc-8w4v-hx9j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-mhhc-8w4v-hx9j) |
| 1.0.0-rc.12 | 7 | 0 | 0 | 0 | 7 | [GHSA-p9cf-rv45-m9f9](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-p9cf-rv45-m9f9) |
| 1.0.0-rc.13 | 5 | 1 | 2 | 1 | 1 | [GHSA-qhx3-m732-qm49](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-qhx3-m732-qm49), [GHSA-c3v7-4ch6-v78m](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c3v7-4ch6-v78m), [GHSA-c23x-g2cp-ff5v](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-c23x-g2cp-ff5v), [GHSA-xhhr-gp2x-234j](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-xhhr-gp2x-234j), [GHSA-vp4x-q6vv-m42h](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-vp4x-q6vv-m42h) |
| 1.1.0 | 8 | 0 | 0 | 0 | 8 | [GHSA-96mm-mq4h-434g](https://github.com/barbacane-dev/barbacane/security/advisories/GHSA-96mm-mq4h-434g) |
| Deployment constraint | 3 | 0 | 0 | 0 | 3 | None |
| **Total** | **83** | **1** | **6** | **20** | **56** | **29** |

Of the 83 findings, the campaign's tests found 65, reading the code during the campaign 13, and a code review of 1.0.0-rc.12 the other 5 (see [Limits](#limits)). The advisories describe each finding, the affected versions and the fix. The most frequent classes were requests that an upstream reads differently from the gateway (paths, query parameters, JSON, form and multipart bodies), checks that a plugin skipped on input it could not read, resources a client could hold without bound, and web cache poisoning.

### Deployment constraints

Three findings depend on the upstream, the rule set or the deployment's sizing, not on how the gateway handles a request, and are documented where they apply:

- **An upstream that routes case-insensitively.** Path segments match case-sensitively, as OpenAPI and RFC 3986 define paths, so `/orders/Export` is `/orders/{id}` at the gateway. Express (by default) and ASP.NET serve their `/orders/export` handler for it. Make the upstream route case-sensitively, or constrain the parameter: see [Request values](../guide/spec-configuration.md#request-values).
- **What the Core Rule Set reads.** At paranoia level 1, CRS looks for SQL injection and cross-site scripting in arguments, cookies, `User-Agent` and `Referer`, not in path segments or other headers. Give path and header parameters a `pattern` or a `format`: see the web application firewall's [current limitations](../guide/waf.md#current-limitations).
- **The memory of requests in flight.** Each request in flight holds an instance of every plugin on its route, and each instance may grow to its plugin's memory limit; nothing bounds them together. Size `--max-requests-in-flight` and the container's memory with the rule in [Requests in flight](cli.md#requests-in-flight). A bound on the whole is planned for 1.2.0.

### What held

- **The plugin sandbox:** no test got a plugin to call a host function its manifest does not declare, to import a WASI function outside the allowed set, or to read or write host memory through a host call.
- **Request smuggling:** in the framing cases between a front proxy, the gateway and the upstreams, no smuggled request reached an upstream.

## Limits

- **In-house.** The people who built Barbacane tested it. An independent audit brings other eyes and other assumptions; this campaign does not replace one.
- **Not exhaustive.** Reading the code, not a test, decided the 23 items of the surface inventory judged not to be attack surface, the 2 whose behaviour is documented instead of changed, and the 75 scenarios judged not to apply. A test covers what it sends, not every request an attacker could.
- **Missed findings.** The five findings fixed in 1.0.0-rc.13, the critical one and two high ones among them, were found by a code review of 1.0.0-rc.12, not by the campaign. Tests for their variants were added afterwards; they reproduce the findings on 1.0.0-rc.12 and pass from 1.0.0-rc.13 on.
- **Four upstreams.** An application on another server or framework can read a request differently from nginx, Express, Tomcat and Flask.
- **Our scores.** The severities are our CVSS 4.0 scores.

## Reporting a vulnerability

Report it privately, as the [security policy](https://github.com/barbacane-dev/barbacane/security/policy) describes.
