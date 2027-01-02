#[cfg(feature = "deps")]
mod compiler_cases;
#[cfg(feature = "deps")]
mod dependency_pin;
#[cfg(feature = "deps")]
mod git_dependency_checkout;
mod chain_output;
mod chains;
mod connection_sets;
mod declares;
mod fail_closed_imports;
mod from_sources;
mod handshake;
mod package_wire;
mod provider;
mod waiver_cycles;
mod waiver_inner;
mod waiver_strict;
#[cfg(feature = "deps")]
mod waiver_oracle;
mod waivers;
mod wire;
mod schema_loading;
