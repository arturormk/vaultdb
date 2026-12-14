//! Where server events go: a file or stderr, never stdout (stdout is the MCP
//! stdio transport).

use std::io::Write;
use std::sync::{Arc, Mutex};

#[derive(Clone)]
pub struct Log(Arc<Mutex<Box<dyn Write + Send>>>);

impl Log {
    pub fn new(w: Box<dyn Write + Send>) -> Log {
        Log(Arc::new(Mutex::new(w)))
    }

    pub fn stderr() -> Log {
        Log::new(Box::new(std::io::stderr()))
    }

    /// A log that discards everything (tests).
    pub fn sink() -> Log {
        Log::new(Box::new(std::io::sink()))
    }

    /// Write one line; control characters are dropped so logged paths and
    /// queries cannot drive a terminal.
    pub fn line(&self, s: &str) {
        let clean: String = s
            .chars()
            .map(|c| if c == '\n' || c == '\r' { ' ' } else { c })
            .filter(|c| !c.is_control() || *c == '\t')
            .collect();
        let mut w = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let _ = writeln!(w, "{clean}");
        let _ = w.flush();
    }
}
