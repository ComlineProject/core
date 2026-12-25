// Standard Uses
use std::sync::Arc;


/// The source files of one schema, kept for reporting.
#[derive(Debug, Clone, Default)]
pub struct CodeMap {
    files: Vec<Arc<FileMap>>,
}

impl CodeMap {
    /// Create a new, empty `CodeMap`.
    pub fn new() -> CodeMap {
        CodeMap::default()
    }

    /// Add a new file to the `CodeMap` and get back a reference to it.
    pub fn insert_file<C, F>(&mut self, filename: F, contents: C) -> Arc<FileMap>
        where F: Into<String>,
              C: Into<String>,
    {
        let fm = Arc::new(FileMap { name: filename.into(), contents: contents.into() });
        self.files.push(Arc::clone(&fm));

        fm
    }

    /// The files that this `CodeMap` contains.
    pub fn files(&self) -> &[Arc<FileMap>] {
        self.files.as_slice()
    }
}

/// A file's name and contents.
#[derive(Clone, Debug)]
pub struct FileMap {
    name: String,
    contents: String,
}

impl FileMap {
    /// Get the name of this `FileMap`.
    pub fn filename(&self) -> &str {
        &self.name
    }

    /// Get the entire content of this file.
    pub fn contents(&self) -> &str {
        &self.contents
    }
}
