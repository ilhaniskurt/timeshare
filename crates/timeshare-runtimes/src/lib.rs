//! Runtime adapters.

mod command;
mod dotnet;
mod npm;
mod util;

use timeshare_app::runtime::RuntimeRegistry;

/// A registry holding every built-in runtime.
pub fn default_registry() -> RuntimeRegistry {
    let mut registry = RuntimeRegistry::new();
    registry.register(Box::new(command::CommandRuntime));
    registry.register(Box::new(dotnet::DotnetRuntime));
    registry.register(Box::new(npm::NpmRuntime));
    registry
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_lookup_by_name() {
        let registry = default_registry();
        assert_eq!(registry.names(), ["command", "dotnet", "npm"]);
        assert!(registry.get("cargo").is_none());
        assert_eq!(
            registry
                .get("command")
                .map(timeshare_app::runtime::RuntimeAdapter::name),
            Some("command")
        );
    }
}
