//! Progress the component reports to the command line tool through a small file.
//! Exit codes alone cannot tell a finished replay from a server that died or never loaded it.

use std::path::Path;
use std::{fs, io};

use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize, Debug, Clone, PartialEq, Eq)]
#[serde(rename_all = "lowercase")]
pub enum Status {
    /// The component is loaded and has its trace file open.
    Ready,
    /// About to run a callback. Written for the last one and otherwise about once a second.
    Running {
        callback: usize,
        name: String,
        /// The recording stops inside this callback: the server died or hung in it.
        unfinished: bool,
    },
    Done {
        code: u8,
        message: String,
    },
}

impl Status {
    pub fn write(&self, path: &Path) -> io::Result<()> {
        fs::write(path, serde_json::to_vec(self)?)
    }

    /// Nothing if the file is missing or only half written; the caller polls.
    pub fn read(path: &Path) -> Option<Self> {
        serde_json::from_slice(&fs::read(path).ok()?).ok()
    }
}
