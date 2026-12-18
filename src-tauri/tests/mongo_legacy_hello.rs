//! A MongoDB 4.4.0 / 4.4.1 server has no `hello` command (it exists from 4.4.2): the connect
//! falls back to `isMaster` (#774). Ignored: it needs such a server, which is not part of the
//! test stack. Start `mongo:4.4.0` without auth on a free localhost port, then run this test
//! with `TABLEMAX_TEST_MONGO_LEGACY_URL=mongodb://127.0.0.1:<port>/` and `--ignored`.
mod common;

use common::mongo_params;
use tablemax_lib::driver;

#[tokio::test]
#[ignore = "needs a MongoDB 4.4.0 / 4.4.1 server (TABLEMAX_TEST_MONGO_LEGACY_URL)"]
async fn connect_falls_back_to_is_master_on_a_server_without_hello() {
    let url = std::env::var("TABLEMAX_TEST_MONGO_LEGACY_URL")
        .expect("TABLEMAX_TEST_MONGO_LEGACY_URL names the 4.4.0 / 4.4.1 server");
    let any = driver::connect(&mongo_params(&url)).await.unwrap();
    let session = any.documents().unwrap().clone();
    assert!(session.server_version().starts_with("4.4."), "{}", session.server_version());
}
