//! The identity an authentication middleware establishes for a request.
//!
//! An authentication middleware sets `x-auth-*` headers and the
//! [`context::AUTH_SUB`] and [`context::AUTH_GROUPS`] values. The gateway drops
//! every `x-auth-*` header a client sends, so any a middleware finds were set
//! by an earlier one in the chain.

use std::collections::BTreeMap;

use crate::context;

/// Forget the identity an earlier authentication middleware set: every
/// `x-auth-*` header in `headers` is removed, and the `auth.sub` and
/// `auth.groups` context values are emptied. An authentication middleware
/// calls this before it sets its own identity, so a chain of them never pairs
/// one middleware's consumer with another's groups.
pub fn clear(headers: &mut BTreeMap<String, String>) {
    headers.retain(|name, _| !name.to_ascii_lowercase().starts_with("x-auth-"));
    context::set(context::AUTH_SUB, "");
    context::set(context::AUTH_GROUPS, "");
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_earlier_identity_is_forgotten() {
        context::clear();
        context::set(context::AUTH_SUB, "alice");
        context::set(context::AUTH_GROUPS, "admins");
        let mut headers = BTreeMap::from([
            ("x-auth-consumer".to_string(), "alice".to_string()),
            ("X-Auth-Consumer-Groups".to_string(), "admins".to_string()),
            ("x-request-id".to_string(), "r1".to_string()),
        ]);

        clear(&mut headers);

        assert_eq!(headers.keys().collect::<Vec<_>>(), ["x-request-id"]);
        assert_eq!(context::get(context::AUTH_SUB).as_deref(), Some(""));
        assert_eq!(context::get(context::AUTH_GROUPS).as_deref(), Some(""));
    }
}
