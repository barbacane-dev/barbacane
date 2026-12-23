// Returns a result for each URL a dispatcher or middleware entry tells the
// gateway to call in plaintext, as the compiler refuses them (E1031): the
// fields `url`, `endpoint`, `opa_url`, `issuer_url` and `introspection_endpoint`,
// an `upstream` HTTP URL, the `url` of each of `endpoints`, with an `http://`,
// `ws://` or `nats://` scheme in any case, and the brokers of a `kafka` entry
// without `tls: true`. A secret reference (`env://`, `file://`) is resolved at
// load and not checked. Severity is defined in the ruleset.

const URL_FIELDS = ["url", "endpoint", "opa_url", "issuer_url", "introspection_endpoint"];
const PLAINTEXT = ["http://", "ws://", "nats://"];

function getSchema() {
  return {
    name: "barbacane-no-plaintext-upstream",
    description: "Reports URLs the gateway would call in plaintext (E1031)",
  };
}

function isPlaintext(url) {
  if (typeof url !== "string") return false;
  const lower = url.trimStart().toLowerCase();
  return PLAINTEXT.some((scheme) => lower.startsWith(scheme));
}

function runRule(input) {
  if (!input || typeof input !== "object" || !input.config || typeof input.config !== "object") {
    return [];
  }
  const config = input.config;
  const name = typeof input.name === "string" ? input.name.split("@")[0] : "";
  const urls = URL_FIELDS.map((field) => config[field]);
  if (typeof config.upstream === "string" && /^https?:\/\//i.test(config.upstream.trimStart())) {
    urls.push(config.upstream);
  }
  if (Array.isArray(config.endpoints)) {
    for (const endpoint of config.endpoints) {
      if (endpoint && typeof endpoint === "object") urls.push(endpoint.url);
    }
  }
  const results = urls
    .filter(isPlaintext)
    .map((url) => ({
      message: `"${name}" calls ${url} in plaintext; use https, wss or tls (E1031 at compile).`,
    }));
  if (name === "kafka" && config.tls !== true && typeof config.brokers === "string") {
    results.push({
      message: `"kafka" reaches the brokers ${config.brokers} without \`tls: true\` (E1031 at compile).`,
    });
  }
  return results;
}
