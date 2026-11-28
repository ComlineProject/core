// Relative Modules
#[cfg(feature = "compiler")]
pub mod grammar;
#[cfg(feature = "compiler")]
pub mod parse;  // Parsing with the checks that keep it from panicking or overflowing
// pub mod parser;
// pub mod ast;

pub const PACKAGE_EXTENSION: &str = "idp";
pub const PACKAGE_CONFIG_FILENAME: &str = concat!("config.", "idp");
