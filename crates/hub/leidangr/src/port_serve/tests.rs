use super::*;
use crate::port::{calls, service};
use serde_json::json;

#[test]
fn a_runner_that_is_not_open_says_so_and_never_no_job() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    rt.block_on(async {
        let r = Runner::with_bus(straumr::Bus::new(straumr::Limits::default()));
        for (method, params) in [
            (calls::GET, json!({"id": "1"})),
            (calls::BUSY_IN_TREE, json!({"top": "/w"})),
            (calls::SLOTS, Value::Null),
        ] {
            let e = serve(&r, method, params)
                .await
                .expect(method)
                .expect_err(method);
            assert_eq!(e.code, runstav::wire::ErrorCode::Unavailable, "{method}");
        }
        // the busy-in of the hub's merge gate has its own name, and a client's row is not one of these
        assert!(serve(&r, "jobs/list", json!({})).await.is_none());
        assert!(
            serve(&r, service::BUSY_IN, json!({"top": "/w"}))
                .await
                .is_none()
        );
    });
}
