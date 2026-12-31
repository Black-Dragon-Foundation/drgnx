//! test-pattern: table

use super::ended_then;
use serde_json::json;
use std::cell::RefCell;

/// A remove ends the sessions of the agent program first, and one that stays keeps all of it.
#[test]
fn a_remove_ends_the_sessions_first_and_refuses_while_one_stays() {
    saman::block_on_current(async {
        let steps = RefCell::new(Vec::new());
        let end = |left: bool| {
            let steps = &steps;
            async move {
                steps.borrow_mut().push("end");
                left
            }
        };
        let remove = || {
            let steps = &steps;
            async move {
                steps.borrow_mut().push("remove");
                Ok(json!(1))
            }
        };
        ended_then("echo", Some(end(false)), remove).await.unwrap();
        assert_eq!(steps.replace(Vec::new()), ["end", "remove"]);
        let refused = ended_then("echo", Some(end(true)), remove)
            .await
            .unwrap_err();
        assert!(refused.message.contains("did not end"), "{refused:?}");
        assert_eq!(steps.replace(Vec::new()), ["end"]);
        // an extension with no agent program has no session to end
        ended_then("echo", None::<std::future::Ready<bool>>, remove)
            .await
            .unwrap();
        assert_eq!(steps.replace(Vec::new()), ["remove"]);
    })
}
