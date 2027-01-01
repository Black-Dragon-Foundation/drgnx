//! Whether a program runs in the terminal (the quit question; docs/develop/terminal.md, "Lifetime"): from the shell's
//! OSC 133 marks when it sends them (C: a command's output starts; A, B, D: back at the prompt), else whether the shell
//! has a child process.

/// The OSC 133 state: none until the shell sends a mark.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    running: Option<bool>,
}

impl Marks {
    /// A mark of KIND (1 prompt start, 2 input start, 3 output start, 4 command end).
    pub fn mark(&mut self, kind: i32) {
        self.running = Some(kind == 3);
    }

    /// Whether a program runs, SHELL_PID being the shell.
    pub fn running(&self, b: &saman::Blocking, shell_pid: u32) -> bool {
        self.running.unwrap_or_else(|| has_children(b, shell_pid))
    }
}

pub use crate::platform::has_children;
