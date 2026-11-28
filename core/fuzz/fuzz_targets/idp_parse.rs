//! Any text as a `config.idp`: parsing never panics or overflows the stack, a
//! config it refuses (a syntax error, a value nested too deep) comes back as a
//! diagnostic with a span, and one that parses is interpreted (its keys
//! checked and frozen) without panicking.

#![no_main]

use comline_core::package::config::idl::parse::parse_config;
use comline_core::package::config::ir::context::ProjectContext;
use comline_core::package::config::ir::interpreter::interpret::interpret_context;
use comline_core_fuzz::check_spans;
use libfuzzer_sys::fuzz_target;

fuzz_target!(|data: &[u8]| {
    let Ok(source) = std::str::from_utf8(data) else { return };
    match parse_config(source) {
        // What `ProjectInterpreter::from_config_source` reports.
        Err(diagnostics) => check_spans(source, &diagnostics),
        Ok(congregation) => {
            let _ = interpret_context(&ProjectContext::with_config(congregation), None);
        }
    }
});
