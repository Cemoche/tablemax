//! A PostgreSQL cancel request is over only once the server has acted on it (#45): after
//! `cancel()` returned on an idle session, the next statement (here a grid commit, `apply`)
//! is never the one cancelled. The server handles a cancel request on a connection of its
//! own, so a request still on its way when `cancel()` returns would hit whatever the session
//! runs next. One loop per route the driver sends cancels on: a direct connection (host
//! resolved again), a counted one (the address the session reached), TLS, and a dial address
//! (what an SSH tunnel's local end is to the driver).

mod common;

use std::sync::Arc;

use common::{params_from_url, pg_urls, ssl};
use tablemax_lib::driver::postgres::connect_postgres;
use tablemax_lib::driver::query::Statement;
use tablemax_lib::driver::tls::SslMode;
use tablemax_lib::driver::{ConnectParams, DriverKind, Session};
use tablemax_lib::traffic::Traffic;

const ROUNDS: usize = 40;

async fn check_idle_cancels_never_hit_the_next_commit(p: &ConnectParams, route: &str) {
    let s: Arc<dyn Session> = connect_postgres(p)
        .await
        .unwrap_or_else(|e| panic!("{route}: {e:?}"));
    s.execute("CREATE TEMP TABLE c45 (id int PRIMARY KEY, v int)")
        .await
        .unwrap();
    s.execute("INSERT INTO c45 VALUES (1, 0)").await.unwrap();
    let canceller = s.canceller();
    let bump = Statement {
        sql: "UPDATE c45 SET v = v + 1 WHERE id = 1".into(),
        params: vec![],
    };
    for round in 0..ROUNDS {
        canceller
            .cancel()
            .await
            .unwrap_or_else(|e| panic!("{route} round {round}: cancel: {e:?}"));
        let o = s
            .apply(std::slice::from_ref(&bump), &[true])
            .await
            .unwrap_or_else(|e| panic!("{route} round {round}: the commit failed: {e:?}"));
        assert!(o.applied, "{route} round {round}: {:?}", o.error);
    }
    let rs = s.execute("SELECT v FROM c45").await.unwrap().result.unwrap();
    assert_eq!(
        format!("{:?}", rs.rows[0][0]),
        format!("{:?}", tablemax_lib::value::CellValue::Int(ROUNDS as i64)),
        "{route}"
    );
    s.close().await.unwrap();
}

#[tokio::test]
async fn an_idle_cancel_never_reaches_the_next_commit() {
    for url in pg_urls() {
        let direct = params_from_url(&url, DriverKind::Postgres);
        check_idle_cancels_never_hit_the_next_commit(&direct, "direct").await;

        let mut counted = direct.clone();
        counted.traffic = Some(Arc::new(Traffic::default()));
        check_idle_cancels_never_hit_the_next_commit(&counted, "counted").await;

        let mut tls = counted.clone();
        tls.host = "127.0.0.1".into();
        tls.ssl = ssl(SslMode::Require, None);
        check_idle_cancels_never_hit_the_next_commit(&tls, "counted TLS").await;

        // `pg16` does not resolve here but is in the certificate: TCP goes to `dial`.
        let mut dial = direct.clone();
        dial.host = "pg16".into();
        dial.ssl = ssl(SslMode::VerifyFull, Some("ca.pem"));
        dial.dial = Some(format!("127.0.0.1:{}", direct.port).parse().unwrap());
        check_idle_cancels_never_hit_the_next_commit(&dial, "dial TLS").await;
    }
}
