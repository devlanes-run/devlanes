//! A fake box daemon for unit tests: it answers one request on a test home's
//! endpoint, so tests can feed the tunnel answers a real daemon would not give.

use std::path::Path;

use devlanes_client::{Frame, Paths};
use devlanes_ipc::{Connection, local::LocalListener};
use devlanes_proto::{Control, Event, Hello, Outcome, Request, Response};
use tokio::{
    sync::mpsc::{UnboundedReceiver, UnboundedSender},
    task::JoinHandle,
};

pub(crate) type TestResult = Result<(), Box<dyn std::error::Error + Send + Sync>>;

/// Paths of a prepared home below `dir`, with the endpoint inside it on Unix
/// so a host's `XDG_RUNTIME_DIR` stays untouched.
pub(crate) fn home(dir: &Path) -> devlanes_client::Result<Paths> {
    #[cfg_attr(windows, expect(unused_mut, reason = "the pipe name stays"))]
    let mut paths = Paths::new(dir.join("home"))?;
    #[cfg(unix)]
    {
        paths.socket = paths.run.join("daemon.sock");
    }
    paths.prepare()?;
    Ok(paths)
}

/// Listens at `paths` and answers the hello and first request of every
/// connection with `answer`, until the task is aborted.
pub(crate) async fn answer_all(
    paths: &Paths,
    answer: impl Fn(&Request) -> Outcome + Send + Sync + 'static,
) -> Result<JoinHandle<()>, devlanes_ipc::local::BindError> {
    let mut listener = LocalListener::bind(&paths.socket).await?;
    let answer = std::sync::Arc::new(answer);
    Ok(tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            let answer = answer.clone();
            tokio::spawn(async move {
                let _ = answer_requests(Connection::new(stream), answer.as_ref()).await;
            });
        }
    }))
}

/// Answers the hello and then every request on `connection` until the client
/// hangs up, which ends it with an error.
async fn answer_requests(
    mut connection: Connection<devlanes_ipc::local::LocalStream>,
    answer: &(dyn Fn(&Request) -> Outcome + Send + Sync),
) -> Result<(), devlanes_ipc::Error> {
    connection.recv().await?;
    connection
        .send(Frame::Control(Control::Hello(Hello::current(0))))
        .await?;
    loop {
        if let Frame::Control(Control::Request(request)) = connection.recv().await? {
            let result = answer(&request);
            connection
                .send(Frame::Control(Control::Response(Response {
                    id: request.id,
                    result,
                })))
                .await?;
        }
    }
}

/// The events and the outcome, if any, a [`script_all`] daemon answers a
/// request with.
type Script = dyn Fn(&Request) -> (Vec<Event>, Option<Outcome>) + Send + Sync;

/// Listens at `paths` and answers every request of every connection with the
/// events `script` gives for it, then its outcome; without one the request
/// stays open, as a follow does. Each request goes to the returned receiver.
pub(crate) async fn script_all(
    paths: &Paths,
    script: impl Fn(&Request) -> (Vec<Event>, Option<Outcome>) + Send + Sync + 'static,
) -> Result<(JoinHandle<()>, UnboundedReceiver<Request>), devlanes_ipc::local::BindError> {
    let mut listener = LocalListener::bind(&paths.socket).await?;
    let script = std::sync::Arc::new(script);
    let (requests, received) = tokio::sync::mpsc::unbounded_channel();
    let task = tokio::spawn(async move {
        while let Ok(stream) = listener.accept().await {
            let (script, requests) = (script.clone(), requests.clone());
            tokio::spawn(async move {
                let _ = play(Connection::new(stream), script.as_ref(), &requests).await;
            });
        }
    });
    Ok((task, received))
}

/// Answers the hello and then every request on `connection` as `script`
/// says, until the client hangs up, which ends it with an error.
async fn play(
    mut connection: Connection<devlanes_ipc::local::LocalStream>,
    script: &Script,
    requests: &UnboundedSender<Request>,
) -> Result<(), devlanes_ipc::Error> {
    connection.recv().await?;
    connection
        .send(Frame::Control(Control::Hello(Hello::current(0))))
        .await?;
    loop {
        let Frame::Control(Control::Request(request)) = connection.recv().await? else {
            continue;
        };
        let (events, outcome) = script(&request);
        let _ = requests.send(request.clone());
        for event in events {
            connection
                .send(Frame::Control(Control::Event(event)))
                .await?;
        }
        if let Some(result) = outcome {
            let response = Response {
                id: request.id,
                result,
            };
            connection
                .send(Frame::Control(Control::Response(response)))
                .await?;
        }
    }
}

/// Listens at `paths`, then for one connection answers the hello and the
/// first request with `answer`. The task returns that request after the
/// client hangs up.
pub(crate) async fn answer_one(
    paths: &Paths,
    answer: impl FnOnce(&Request) -> Outcome + Send + 'static,
) -> Result<JoinHandle<Result<Request, devlanes_ipc::Error>>, devlanes_ipc::local::BindError> {
    let mut listener = LocalListener::bind(&paths.socket).await?;
    Ok(tokio::spawn(async move {
        let mut connection = Connection::new(listener.accept().await?);
        connection.recv().await?;
        connection
            .send(Frame::Control(Control::Hello(Hello::current(0))))
            .await?;
        let request = loop {
            if let Frame::Control(Control::Request(request)) = connection.recv().await? {
                break request;
            }
        };
        connection
            .send(Frame::Control(Control::Response(Response {
                id: request.id,
                result: answer(&request),
            })))
            .await?;
        // Held until the client leaves, as a daemon would.
        while connection.recv().await.is_ok() {}
        Ok(request)
    }))
}
