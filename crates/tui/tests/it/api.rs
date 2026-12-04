//! What the TUI's daemon client sends, read off a fake daemon's socket: the
//! params of the requests that pair and connect, which the in-memory
//! `FakeApi` of the other tests never sees.

use std::time::Duration;

use devlanes_client::{Frame, Hello, Method, Paths};
use devlanes_ipc::{Connection, local::LocalListener};
use devlanes_proto::{Control, Outcome, Response};
use devlanes_tui::{ClientApi, ConnectEvent, ConnectSession, DaemonApi, connect::P2pCodeText};
use serde_json::{Value, json};
use tokio::{sync::mpsc, time::timeout};

type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// Daemon paths in `home`, with the socket inside the test's directory
/// even when the host exports `XDG_RUNTIME_DIR`. A Windows pipe is named
/// after the home, so it is unique.
fn test_paths(home: &std::path::Path) -> devlanes_client::Result<Paths> {
    #[cfg_attr(windows, expect(unused_mut, reason = "the pipe name stays"))]
    let mut paths = Paths::new(home)?;
    #[cfg(unix)]
    {
        paths.socket = paths.run.join("daemon.sock");
    }
    Ok(paths)
}

/// Answers every request on every connection with `{}`, sending each
/// request's method and params to `seen`.
async fn record(
    mut listener: LocalListener,
    seen: mpsc::UnboundedSender<(Method, Value)>,
) -> Result<(), devlanes_ipc::Error> {
    loop {
        let stream = listener.accept().await?;
        let seen = seen.clone();
        tokio::spawn(async move {
            let mut connection = Connection::new(stream);
            connection.recv().await?;
            connection
                .send(Frame::Control(Control::Hello(Hello::current(0))))
                .await?;
            while let Ok(Frame::Control(Control::Request(request))) = connection.recv().await {
                let _ = seen.send((request.method, request.params));
                connection
                    .send(Frame::Control(Control::Response(Response {
                        id: request.id,
                        result: Outcome::Ok { data: json!({}) },
                    })))
                    .await?;
            }
            Ok::<_, devlanes_ipc::Error>(())
        });
    }
}

/// Reads `session` until the request ends.
async fn finish(mut session: ConnectSession) -> TestResult {
    while let Some(event) = session.events.recv().await {
        if let ConnectEvent::Done(result) = event {
            result?;
            break;
        }
    }
    Ok(())
}

/// `p` asks for a pairing code, `s` for a short one, the form pairs with
/// `{p2p_code, name}`, Enter and the form connect with `once`, and
/// forgetting a box sends `forget`: the params the daemon reads, as
/// `Method::RemotePair`, `Method::Connect` and `Method::Disconnect`
/// document them.
#[tokio::test]
async fn pairing_requests_carry_the_params_the_daemon_reads() -> TestResult {
    timeout(Duration::from_secs(20), async {
        let temp = tempfile::tempdir()?;
        let paths = test_paths(&temp.path().join("home"))?;
        paths.prepare()?;
        let listener = LocalListener::bind(&paths.socket).await?;
        let (seen_tx, mut seen) = mpsc::unbounded_channel();
        let server = tokio::spawn(record(listener, seen_tx));
        let api = ClientApi::connect(paths, None, None).await?;
        api.pair().await?;
        api.mint_short_code().await?;
        finish(
            api.pair_p2p(P2pCodeText::new("dlp1examplecode"), Some("acme".into()))
                .await?,
        )
        .await?;
        finish(api.connect("hetzner".into()).await?).await?;
        api.forget("acme".into()).await?;
        let mut requests = Vec::new();
        for _ in 0..5 {
            requests.push(seen.recv().await.ok_or("the fake daemon stopped")?);
        }
        server.abort();
        assert_eq!(
            requests,
            [
                (Method::RemotePair, json!({"p2p_code": true})),
                (Method::RemotePair, json!({})),
                (
                    Method::Connect,
                    json!({"p2p_code": "dlp1examplecode", "name": "acme", "once": true})
                ),
                (Method::Connect, json!({"host": "hetzner", "once": true})),
                (Method::Disconnect, json!({"host": "acme", "forget": true})),
            ]
        );
        Ok(())
    })
    .await?
}
