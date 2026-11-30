//! One connection: the hello and its checks, then a reader that forwards
//! allowed messages to the host task and a writer that drains the outbox.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use bytes::BytesMut;
use devlanes_gui_codec::select;
use devlanes_gui_proto::{
    ClientMessage, CodecOffer, DecodeError, Hello, HostMessage, PROTOCOL_VERSION, Refusal,
    RefusalReason, Role, SessionId, Token,
};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio_util::sync::CancellationToken;

use crate::HELLO_TIMEOUT;
use crate::hub::Inbox;
use crate::outbox::Outbox;

/// How long a refusal may take to write.
const REFUSAL_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(2);

/// What every connection needs to know from the options.
#[derive(Debug)]
pub(crate) struct Settings {
    /// The control token, if the control role is served.
    pub(crate) token: Option<Token>,
    /// The encoders the host offers.
    pub(crate) encoders: Vec<CodecOffer>,
    /// The write queue cap.
    pub(crate) write_queue_cap: usize,
    /// One permit per welcomed connection.
    pub(crate) welcomed: Arc<Semaphore>,
}

/// Why the hello could not be read.
#[derive(Debug)]
enum HelloError {
    /// The peer closed or the read failed.
    Io,
    /// The bytes are not a hello of this version.
    Decode(DecodeError),
}

/// The connections still saying hello, oldest first. One more past the cap
/// closes the oldest, so peers that connect and say nothing cannot keep
/// new connections, the daemon's included, out.
#[derive(Debug)]
pub(crate) struct Hellos {
    queue: Mutex<VecDeque<(u64, CancellationToken)>>,
    next: AtomicU64,
    cap: usize,
}

impl Hellos {
    /// An empty queue of at most `cap` connections.
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            queue: Mutex::new(VecDeque::new()),
            next: AtomicU64::new(0),
            cap,
        }
    }

    /// The queue; a panic while it was held cannot leave it inconsistent.
    fn queue(&self) -> MutexGuard<'_, VecDeque<(u64, CancellationToken)>> {
        self.queue
            .lock()
            .unwrap_or_else(|poison| poison.into_inner())
    }

    /// A place for a new connection, closing the oldest one at the cap.
    pub(crate) fn admit(self: &Arc<Self>) -> PendingHello {
        let id = self.next.fetch_add(1, Ordering::Relaxed);
        let token = CancellationToken::new();
        let mut queue = self.queue();
        if queue.len() >= self.cap
            && let Some((_, oldest)) = queue.pop_front()
        {
            tracing::debug!("closing the oldest GUI connection still without a hello");
            oldest.cancel();
        }
        queue.push_back((id, token.clone()));
        PendingHello {
            hellos: self.clone(),
            id,
            token,
        }
    }
}

/// One connection's place among those still saying hello; dropping it
/// gives the place up.
#[derive(Debug)]
pub(crate) struct PendingHello {
    hellos: Arc<Hellos>,
    id: u64,
    token: CancellationToken,
}

impl Drop for PendingHello {
    /// Leaves the queue.
    fn drop(&mut self) {
        self.hellos.queue().retain(|(id, _)| *id != self.id);
    }
}

/// Runs one connection to its end. `pending` is its place among the
/// connections still saying hello, given up once the hello is read; a newer
/// connection may take it first, which closes this one.
pub(crate) async fn run<S>(
    stream: S,
    pending: PendingHello,
    inbox: mpsc::Sender<Inbox>,
    settings: Arc<Settings>,
) where
    S: AsyncRead + AsyncWrite + Send + Unpin + 'static,
{
    let (mut reader, mut writer) = tokio::io::split(stream);
    let mut buf = BytesMut::with_capacity(16 * 1024);
    let hello = tokio::select! {
        hello = tokio::time::timeout(HELLO_TIMEOUT, read_hello(&mut reader, &mut buf)) => hello,
        _ = pending.token.cancelled() => return,
    };
    drop(pending);
    let hello = match hello {
        Ok(Ok(hello)) => hello,
        Ok(Err(HelloError::Decode(DecodeError::VersionMismatch { theirs, .. }))) => {
            let message = format!(
                "this GUI host speaks protocol version {PROTOCOL_VERSION}, the client {theirs}"
            );
            refuse(&mut writer, RefusalReason::VersionMismatch, message).await;
            return;
        }
        Ok(Err(HelloError::Decode(error))) => {
            // Not this protocol, or garbage: there is nobody to answer.
            tracing::debug!(%error, "closing a GUI connection without a valid hello");
            return;
        }
        Ok(Err(HelloError::Io)) | Err(_) => return,
    };
    let codec = match check(&hello, &settings) {
        Ok(codec) => codec,
        Err((reason, message)) => {
            refuse(&mut writer, reason, message.to_owned()).await;
            return;
        }
    };
    // Held for the rest of the connection.
    let Ok(_place) = settings.welcomed.clone().try_acquire_owned() else {
        tracing::debug!("refusing a GUI connection past the limit");
        let message = "too many GUI connections".to_owned();
        refuse(&mut writer, RefusalReason::Other, message).await;
        return;
    };
    let role = hello.role;
    let outbox = Arc::new(Outbox::new(settings.write_queue_cap));
    let (reply_tx, reply_rx) = oneshot::channel();
    let join = Inbox::Join {
        hello,
        codec,
        outbox: outbox.clone(),
        reply: reply_tx,
    };
    if inbox.send(join).await.is_err() {
        return;
    }
    let Ok(session) = reply_rx.await else {
        return;
    };
    let write = write_loop(&mut writer, &outbox);
    tokio::pin!(write);
    let mut ended = tokio::select! {
        _ = &mut write => Ended::Written,
        ended = read_loop(&mut reader, buf, role, session, &inbox) => ended,
        // Past the write cap: drop the stream now, even mid-write.
        _ = outbox.discarded() => Ended::Discarded,
    };
    // The host task ended (a stop for good, after it queued every window's
    // Closed): what it queued still goes out, or a viewer that happened to
    // send something meanwhile would lose its last messages. Serving gives
    // the writers a grace for this and then stops them.
    if ended == Ended::HostGone {
        ended = tokio::select! {
            _ = &mut write => Ended::Written,
            _ = outbox.discarded() => Ended::Discarded,
        };
    }
    // Everything is written and the write side shut down, but the peer may
    // still send (an acknowledgement in flight). Closing a socket with
    // unread data resets the connection, and Windows then discards what the
    // peer had not read yet, our last messages included: read on until the
    // peer closes too, at most `LINGER`.
    if ended == Ended::Written {
        let _ = tokio::time::timeout(LINGER, discard(&mut reader)).await;
    }
    outbox.close(false);
    // Fails only once the host task ended, which forgets every session.
    let _ = inbox.send(Inbox::Leave { session }).await;
}

/// Checks the role, the token and, for a viewer, that both ends share a
/// codec. Returns the viewer's codec, or the refusal.
fn check(
    hello: &Hello,
    settings: &Settings,
) -> Result<Option<CodecOffer>, (RefusalReason, &'static str)> {
    match hello.role {
        Role::Viewer => match select(&settings.encoders, &hello.decoders) {
            Some(chosen) => Ok(Some(CodecOffer {
                codec: chosen.codec,
                hardware: chosen.encoder_hardware,
            })),
            None => Err((
                RefusalReason::Other,
                "the viewer decodes no codec this host encodes",
            )),
        },
        Role::Tool => Ok(None),
        Role::Control => match (&settings.token, &hello.token) {
            (None, _) => Err((
                RefusalReason::RoleNotSupported,
                "this GUI host has no control connection",
            )),
            (Some(ours), Some(theirs)) if ours == theirs => Ok(None),
            (Some(_), _) => Err((RefusalReason::BadToken, "the control token is wrong")),
        },
        Role::Input | Role::Unknown(_) => Err((
            RefusalReason::RoleNotSupported,
            "this GUI host does not serve that role",
        )),
    }
}

/// Reads until the hello is complete.
async fn read_hello<R: AsyncRead + Unpin>(
    reader: &mut R,
    buf: &mut BytesMut,
) -> Result<Hello, HelloError> {
    loop {
        if let Some(hello) = ClientMessage::decode_hello(buf).map_err(HelloError::Decode)? {
            return Ok(hello);
        }
        match reader.read_buf(buf).await {
            Ok(0) | Err(_) => return Err(HelloError::Io),
            Ok(_) => {}
        }
    }
}

/// Sends a refusal and closes the write side, giving up after
/// [`REFUSAL_TIMEOUT`] on a peer that does not read.
async fn refuse<W: AsyncWrite + Unpin>(writer: &mut W, reason: RefusalReason, message: String) {
    let mut out = BytesMut::new();
    let refusal = HostMessage::Refused(Refusal { reason, message });
    let send = async {
        if refusal.encode(&mut out).is_ok() {
            let _ = writer.write_all(&out).await;
        }
        let _ = writer.shutdown().await;
    };
    let _ = tokio::time::timeout(REFUSAL_TIMEOUT, send).await;
}

/// How long a connection whose writer is done reads on for its peer to
/// close, as long as serving's own grace for its connections.
const LINGER: std::time::Duration = std::time::Duration::from_secs(2);

/// Reads and drops what the peer sends until it closes or fails.
async fn discard<R: AsyncRead + Unpin>(reader: &mut R) {
    let mut sink = [0u8; 4096];
    while let Ok(1..) = reader.read(&mut sink).await {}
}

/// Why a connection's loops ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Ended {
    /// The writer wrote everything and shut its side down, or failed.
    Written,
    /// The connection went past its write cap.
    Discarded,
    /// The peer closed, failed or broke the protocol.
    Peer,
    /// The host task is gone.
    HostGone,
}

/// Forwards each message the role may send; returns on the first one it may
/// not, on a decode error, at the end of the stream ([`Ended::Peer`]), or
/// when the host task is gone ([`Ended::HostGone`]).
async fn read_loop<R: AsyncRead + Unpin>(
    reader: &mut R,
    mut buf: BytesMut,
    role: Role,
    session: SessionId,
    inbox: &mpsc::Sender<Inbox>,
) -> Ended {
    loop {
        loop {
            match ClientMessage::decode(&mut buf) {
                Ok(Some(message)) if message.allowed_for(role) => {
                    if inbox
                        .send(Inbox::Message { session, message })
                        .await
                        .is_err()
                    {
                        return Ended::HostGone;
                    }
                }
                // The message itself is not logged: it may carry clipboard text.
                Ok(Some(_)) => {
                    tracing::debug!(
                        ?role,
                        "closing a GUI connection that sent a message its role may not"
                    );
                    return Ended::Peer;
                }
                Ok(None) => break,
                Err(error) => {
                    tracing::debug!(%error, "closing a GUI connection that sent an invalid message");
                    return Ended::Peer;
                }
            }
        }
        match reader.read_buf(&mut buf).await {
            Ok(0) | Err(_) => return Ended::Peer,
            Ok(_) => {}
        }
    }
}

/// Writes what the outbox holds until it is closed and empty or a write fails.
async fn write_loop<W: AsyncWrite + Unpin>(writer: &mut W, outbox: &Outbox) {
    while let Some(message) = outbox.pop().await {
        if writer.write_all(&message).await.is_err() {
            return;
        }
    }
    let _ = writer.shutdown().await;
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use bytes::Bytes;
    use devlanes_gui_proto::{LockState, WindowId};
    use tokio::io::{AsyncReadExt, DuplexStream};

    use super::*;

    /// `message` as bytes on the wire.
    fn wire(message: &HostMessage) -> Bytes {
        let mut out = BytesMut::new();
        message.encode(&mut out).expect("encodes");
        out.freeze()
    }

    /// Writes `message` from the client's end.
    async fn send(client: &mut DuplexStream, message: ClientMessage) {
        let mut out = BytesMut::new();
        message.encode(&mut out).expect("encodes");
        client.write_all(&out).await.expect("written");
    }

    /// A host task that ends with a stop for good queues every window's
    /// Closed and closes the queue, then goes. A client that sends something
    /// then (an acknowledgement, a keep-alive) while the writer still waits
    /// for it to read makes the reader see the host gone: the connection
    /// still writes everything queued, Closed last, before it ends.
    #[tokio::test(start_paused = true)]
    async fn what_the_host_queued_goes_out_after_it_ended() {
        // Smaller than what is queued, so the writer waits for the client.
        let (mut client, server) = tokio::io::duplex(64);
        let settings = Arc::new(Settings {
            token: None,
            encoders: Vec::new(),
            write_queue_cap: 1 << 20,
            welcomed: Arc::new(Semaphore::new(4)),
        });
        let (inbox, mut host) = mpsc::channel(8);
        let connection = tokio::spawn(run(
            server,
            Arc::new(Hellos::new(4)).admit(),
            inbox,
            settings,
        ));
        let hello = Hello {
            role: Role::Tool,
            client_id: "test".into(),
            client_name: "test".into(),
            decoders: Vec::new(),
            features: Vec::new(),
            token: None,
        };
        send(&mut client, ClientMessage::Hello(hello)).await;
        let Some(Inbox::Join { outbox, reply, .. }) = host.recv().await else {
            panic!("no join");
        };
        reply.send(SessionId(1)).expect("joined");
        for _ in 0..1000 {
            outbox.push(wire(&HostMessage::Heartbeat)).expect("queued");
        }
        let closed = HostMessage::LockChanged {
            window: WindowId(1),
            state: LockState::Closed,
        };
        outbox.push(wire(&closed)).expect("queued");
        outbox.close(true);
        drop(host);
        send(&mut client, ClientMessage::KeepAlive).await;
        // On the paused clock every task runs before the sleep ends: the
        // reader has seen the host gone.
        tokio::time::sleep(Duration::from_secs(1)).await;

        let mut bytes = Vec::new();
        client.read_to_end(&mut bytes).await.expect("read");
        let mut buf = BytesMut::from(&bytes[..]);
        let mut last = None;
        while let Some(message) = HostMessage::decode(&mut buf).expect("decodes") {
            last = Some(message);
        }
        assert_eq!(last, Some(closed), "the queue's end was lost");
        connection.await.expect("the connection ends");
    }

    /// Over TCP, a client message that arrives after the host wrote its
    /// last message and stopped reading must not cost the client that
    /// message: closing a socket with unread data resets the connection, and
    /// Windows then discards what the client had not read yet. The host
    /// shuts its side down and reads until the client closes instead.
    #[tokio::test]
    async fn a_client_that_speaks_last_still_reads_the_end_over_tcp() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind");
        let address = listener.local_addr().expect("address");
        let mut client = tokio::net::TcpStream::connect(address)
            .await
            .expect("connect");
        let (server, _) = listener.accept().await.expect("accept");
        let settings = Arc::new(Settings {
            token: None,
            encoders: Vec::new(),
            write_queue_cap: 1 << 20,
            welcomed: Arc::new(Semaphore::new(4)),
        });
        let (inbox, mut host) = mpsc::channel(8);
        let connection = tokio::spawn(run(
            server,
            Arc::new(Hellos::new(4)).admit(),
            inbox,
            settings,
        ));
        let hello = Hello {
            role: Role::Tool,
            client_id: "test".into(),
            client_name: "test".into(),
            decoders: Vec::new(),
            features: Vec::new(),
            token: None,
        };
        let mut out = BytesMut::new();
        ClientMessage::Hello(hello)
            .encode(&mut out)
            .expect("encodes");
        client.write_all(&out).await.expect("written");
        let Some(Inbox::Join { outbox, reply, .. }) = host.recv().await else {
            panic!("no join");
        };
        reply.send(SessionId(1)).expect("joined");
        let closed = HostMessage::LockChanged {
            window: WindowId(1),
            state: LockState::Closed,
        };
        outbox.push(wire(&closed)).expect("queued");
        outbox.close(true);
        // The writer sends the queue and the connection stops reading; the
        // client's message comes after, unread.
        let _ = tokio::time::timeout(Duration::from_millis(300), async {
            while !connection.is_finished() {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        let mut out = BytesMut::new();
        ClientMessage::KeepAlive.encode(&mut out).expect("encodes");
        client.write_all(&out).await.expect("written");
        // Long enough on loopback for a reset to arrive before the read.
        tokio::time::sleep(Duration::from_millis(200)).await;

        let mut bytes = Vec::new();
        let read = client.read_to_end(&mut bytes).await;
        let mut buf = BytesMut::from(&bytes[..]);
        let mut last = None;
        while let Ok(Some(message)) = HostMessage::decode(&mut buf) {
            last = Some(message);
        }
        assert_eq!(last, Some(closed), "lost to {read:?}");
        drop(client);
        tokio::time::timeout(Duration::from_secs(10), connection)
            .await
            .expect("the connection ends once the client closed")
            .expect("no panic");
    }
}
