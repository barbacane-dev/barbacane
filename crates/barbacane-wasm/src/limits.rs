//! Resource limits for WASM plugin execution.
//!
//! Per SPEC-003 section 6.2, each WASM instance is constrained:
//! - Linear memory: 16 MB
//! - Execution time per call: 100 ms
//! - Stack size: 1 MB

/// The most fuel one call runs with, however large its payload: the ceiling a
/// plugin may declare (`E1044`).
pub const MAX_CALL_FUEL: u64 = 10_000_000_000;

/// The longest wall-clock budget one call runs with, in ms, however large its
/// payload: the ceiling a plugin may declare (`E1044`).
pub const MAX_CALL_TIMEOUT_MS: u64 = 10_000;

/// Resource limits for plugin execution.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PluginLimits {
    /// Maximum linear memory in bytes (default: 16 MB).
    pub max_memory_bytes: usize,

    /// Maximum stack size in bytes (default: 1 MB). Set on the engine when it
    /// is built, for every plugin; a plugin's `[limits]` does not change it.
    pub max_stack_bytes: usize,

    /// Maximum execution time per call in milliseconds (default: 100 ms).
    pub max_execution_ms: u64,

    /// Fuel amount that approximates the execution time limit.
    /// This is calibrated to roughly correspond to max_execution_ms.
    pub max_fuel: u64,

    /// Whether `max_fuel` was declared (in `plugin.toml` or the spec): a
    /// declared value is the call's fuel whatever its payload.
    pub fuel_declared: bool,

    /// Whether `max_execution_ms` was declared: a declared value is the call's
    /// deadline whatever its payload.
    pub timeout_declared: bool,
}

impl Default for PluginLimits {
    fn default() -> Self {
        Self {
            max_memory_bytes: 16 * 1024 * 1024, // 16 MB
            max_stack_bytes: 1024 * 1024,       // 1 MB
            max_execution_ms: 100,              // 100 ms
            // Fuel is calibrated experimentally. This value gives roughly 100ms
            // on typical hardware. May need adjustment based on benchmarks.
            max_fuel: 100_000_000,
            fuel_declared: false,
            timeout_declared: false,
        }
    }
}

impl PluginLimits {
    /// The fuel and wall-clock budget (ms) of one call with a `payload_len`
    /// byte payload. A large payload needs more instructions to deserialize,
    /// so a default fuel grows with it, 100 per byte, and a default deadline
    /// by the same factor; neither passes its ceiling, nor drops below the
    /// plugin's limit. A declared value stays as declared.
    pub fn call_budget(&self, payload_len: usize) -> (u64, u64) {
        let fuel_ceiling = MAX_CALL_FUEL.max(self.max_fuel);
        let grown_fuel = self
            .max_fuel
            .max((payload_len as u64).saturating_mul(100))
            .min(fuel_ceiling);
        let ratio = (grown_fuel / self.max_fuel.max(1)).max(1);
        let fuel = if self.fuel_declared {
            self.max_fuel
        } else {
            grown_fuel
        };
        let deadline = if self.timeout_declared {
            self.max_execution_ms.max(1)
        } else {
            let deadline_ceiling = MAX_CALL_TIMEOUT_MS.max(self.max_execution_ms);
            self.max_execution_ms
                .max(1)
                .saturating_mul(ratio)
                .min(deadline_ceiling)
        };
        (fuel, deadline)
    }

    /// Create limits with custom memory size.
    pub fn with_memory(mut self, bytes: usize) -> Self {
        self.max_memory_bytes = bytes;
        self
    }

    /// Create limits with custom stack size.
    pub fn with_stack(mut self, bytes: usize) -> Self {
        self.max_stack_bytes = bytes;
        self
    }

    /// Create limits with custom execution timeout.
    pub fn with_timeout(mut self, ms: u64) -> Self {
        self.max_execution_ms = ms;
        // Adjust fuel proportionally
        self.max_fuel = ms * 1_000_000;
        self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_call_budget_grows_with_its_payload_up_to_the_ceilings() {
        let limits = PluginLimits::default();
        assert_eq!(limits.call_budget(0), (100_000_000, 100));
        assert_eq!(limits.call_budget(10_000_000), (1_000_000_000, 1_000));
        assert_eq!(
            limits.call_budget(500_000_000),
            (MAX_CALL_FUEL, MAX_CALL_TIMEOUT_MS)
        );
        assert_eq!(
            limits.call_budget(usize::MAX),
            (MAX_CALL_FUEL, MAX_CALL_TIMEOUT_MS)
        );
    }

    #[test]
    fn a_declared_fuel_or_timeout_is_a_cap_whatever_the_payload() {
        let fuel_only = PluginLimits {
            max_fuel: 20_000_000,
            fuel_declared: true,
            ..PluginLimits::default()
        };
        assert_eq!(fuel_only.call_budget(10_000_000), (20_000_000, 5_000));

        let timeout_only = PluginLimits {
            max_execution_ms: 50,
            timeout_declared: true,
            ..PluginLimits::default()
        };
        assert_eq!(timeout_only.call_budget(10_000_000), (1_000_000_000, 50));

        let both = PluginLimits {
            max_fuel: 20_000_000,
            max_execution_ms: 50,
            fuel_declared: true,
            timeout_declared: true,
            ..PluginLimits::default()
        };
        assert_eq!(both.call_budget(500_000_000), (20_000_000, 50));
    }

    #[test]
    fn default_limits() {
        let limits = PluginLimits::default();
        assert_eq!(limits.max_memory_bytes, 16 * 1024 * 1024);
        assert_eq!(limits.max_stack_bytes, 1024 * 1024);
        assert_eq!(limits.max_execution_ms, 100);
    }

    #[test]
    fn custom_limits() {
        let limits = PluginLimits::default()
            .with_memory(32 * 1024 * 1024)
            .with_stack(2 * 1024 * 1024)
            .with_timeout(200);

        assert_eq!(limits.max_memory_bytes, 32 * 1024 * 1024);
        assert_eq!(limits.max_stack_bytes, 2 * 1024 * 1024);
        assert_eq!(limits.max_execution_ms, 200);
    }
}
