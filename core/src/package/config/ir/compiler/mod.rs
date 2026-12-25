// Relative Modules
pub mod interpret;

// Standard Uses
use std::path::Path;


pub trait Compile {
    type Output;

    /// Compile from a raw configuration string. Implementations must surface a
    /// parse failure through `Self::Output`, not panic.
    fn from_source(source: &str) -> Self::Output;

    /// Compile from a file path
    fn from_origin(origin: &Path) -> Self::Output;
}
