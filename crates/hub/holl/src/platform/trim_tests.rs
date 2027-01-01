//! The heap's trim after a tool's call (glibc's allocator).

use std::sync::Arc;

use mimir::Tool;

use crate::sessions::GiveBack;

/// A tool whose call leaves 96 MiB behind.
#[derive(Default)]
struct Grows {
    held: std::sync::Mutex<Vec<Vec<u8>>>,
    /// The trims that the process had while the call ran.
    inside: std::sync::atomic::AtomicU64,
}

struct Shared(Arc<Grows>);

impl Tool<()> for Shared {
    fn name(&self) -> &str {
        "grows"
    }
    fn description(&self) -> &str {
        "grows"
    }
    fn input_schema(&self) -> serde_json::Value {
        serde_json::json!({"type": "object"})
    }
    fn output_schema(&self) -> Option<serde_json::Value> {
        None
    }
    fn always_load(&self) -> bool {
        false
    }
    fn check(&self, _args: &serde_json::Value) -> Result<(), mimir::ArgsError> {
        Ok(())
    }
    fn call<'a>(
        &'a self,
        _ctx: &'a (),
        _args: serde_json::Value,
    ) -> mimir::BoxFuture<'a, mimir::ToolResult> {
        Box::pin(async move {
            *saman::lock(&self.0.held) = (0..24_576).map(|_| vec![1u8; 4096]).collect();
            self.0
                .inside
                .store(draugr::heap::trims(), std::sync::atomic::Ordering::Relaxed);
            mimir::ToolResult::Ok {
                text: String::new(),
                structured: None,
            }
        })
    }
}

/// The end of a tool's call gives back what it left the process larger by; nothing is given back while it runs.
#[test]
fn the_end_of_a_tool_call_gives_back_what_it_grew_by() {
    saman::block_on_current(async {
        let grows = Arc::new(Grows::default());
        let tool = GiveBack(Box::new(Shared(grows.clone())));
        let before = draugr::heap::trims();
        tool.call(&(), serde_json::json!({})).await;
        assert_eq!(
            grows.inside.load(std::sync::atomic::Ordering::Relaxed),
            before
        );
        assert_eq!(draugr::heap::trims(), before + 1);
    })
}
