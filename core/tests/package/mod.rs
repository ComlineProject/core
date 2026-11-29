#[cfg(feature = "deps")]
mod compiler_cases;
#[cfg(feature = "deps")]
mod dependency_pin;
#[cfg(feature = "deps")]
mod git_dependency_checkout;
mod chain_output;
mod chains;
mod connection_sets;
mod encodings;
mod fail_closed_imports;
mod from_sources;
mod handshake;
mod package_wire;
mod provider;
mod unverified;
mod unverified_cycles;
mod unverified_inner;
mod unverified_strict;
#[cfg(feature = "deps")]
mod unverified_oracle;
mod wire;
mod schema_loading;
