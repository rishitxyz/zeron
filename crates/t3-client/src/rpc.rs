//! T3 orchestration v2 uses Effect RPC's JSON socket protocol.
use anyhow::{Context, Result, bail, ensure};
use futures::{SinkExt, StreamExt};
use serde::Deserialize;
use serde_json::{Value, json};
use std::{collections::HashMap, time::Duration};
use tokio::{
    net::TcpStream,
    sync::mpsc,
    time::{self, Instant},
};
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, tungstenite::Message};
use uuid::Uuid;

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;
type Reply = mpsc::Sender<Result<Value>>;
pub(crate) const TIMEOUT: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub(crate) struct Rpc {
    tx: mpsc::UnboundedSender<Command>,
    pub(crate) http: reqwest::Client,
    pub(crate) port: u16,
}

enum Command {
    Start(String, &'static str, Value, Reply),
    Cancel(String),
}

pub(crate) struct Stream {
    id: String,
    rpc: Rpc,
    rx: mpsc::Receiver<Result<Value>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.rpc.tx.send(Command::Cancel(self.id.clone()));
    }
}

impl Stream {
    pub async fn next(&mut self) -> Result<Value> {
        self.rx.recv().await.context("T3 subscription ended")?
    }

    pub async fn first(&mut self) -> Result<Value> {
        time::timeout(TIMEOUT, self.next())
            .await
            .context("T3 request timed out")?
    }
}

impl Rpc {
    pub async fn connect(port: u16, bearer: &str) -> Result<Self> {
        #[derive(Deserialize)]
        struct Ticket {
            ticket: String,
        }
        let http = reqwest::Client::builder()
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(TIMEOUT)
            .build()?;
        let ticket: Ticket = http
            .post(format!(
                "http://127.0.0.1:{port}/api/auth/websocket-ticket/rpc"
            ))
            .header("x-t3-orchestration-protocol", "2")
            .bearer_auth(bearer)
            .send()
            .await?
            .error_for_status()?
            .json()
            .await?;
        let mut url =
            reqwest::Url::parse(&format!("ws://127.0.0.1:{port}/ws?orchestrationProtocol=2"))?;
        url.query_pairs_mut()
            .append_pair("wsTicket", &ticket.ticket);
        let (socket, _) = time::timeout(TIMEOUT, tokio_tungstenite::connect_async(url.as_str()))
            .await
            .context("T3 handshake timed out")?
            .map_err(|_| anyhow::anyhow!("T3 rejected the WebSocket connection"))?;
        let (tx, rx) = mpsc::unbounded_channel();
        tokio::spawn(async move {
            let mut pending = HashMap::new();
            if let Err(error) = pump(socket, rx, &mut pending).await {
                for reply in pending.values() {
                    let _ = reply.try_send(Err(anyhow::anyhow!("T3 connection closed: {error}")));
                }
            }
        });
        Ok(Self { tx, http, port })
    }

    pub fn request(&self, method: &'static str, payload: Value) -> Result<Stream> {
        let id = Uuid::new_v4().to_string();
        let (tx, rx) = mpsc::channel(256);
        self.tx
            .send(Command::Start(id.clone(), method, payload, tx))
            .map_err(|_| anyhow::anyhow!("T3 disconnected"))?;
        Ok(Stream {
            id,
            rpc: self.clone(),
            rx,
        })
    }
}

async fn write(socket: &mut Socket, value: Value) -> Result<()> {
    time::timeout(TIMEOUT, socket.send(Message::Text(value.to_string()))).await??;
    Ok(())
}

async fn pump(
    mut socket: Socket,
    mut commands: mpsc::UnboundedReceiver<Command>,
    pending: &mut HashMap<String, Reply>,
) -> Result<()> {
    let mut heartbeat = time::interval(Duration::from_secs(5));
    let mut last = Instant::now();
    loop {
        tokio::select! {
            cmd = commands.recv() => match cmd {
                None => return Ok(()),
                Some(Command::Cancel(id)) => {
                    if pending.remove(&id).is_some() {
                        write(&mut socket, json!({"_tag":"Interrupt","requestId":id})).await?;
                    }
                }
                Some(Command::Start(id, tag, payload, tx)) => {
                    pending.insert(id.clone(), tx);
                    write(&mut socket, json!({"_tag":"Request","id":id,"tag":tag,"payload":payload,"headers":[]})).await?;
                }
            },
            _ = heartbeat.tick() => {
                ensure!(last.elapsed() < TIMEOUT, "T3 stopped responding");
                write(&mut socket, json!({"_tag":"Ping"})).await?;
            }
            incoming = socket.next() => {
                let msg = incoming.context("socket ended")??;
                last = Instant::now();
                match msg {
                    Message::Close(_) => bail!("server closed socket"),
                    Message::Ping(_) | Message::Pong(_) => continue,
                    _ => {}
                }
                let frame: Frame = serde_json::from_slice(&msg.into_data())?;
                match frame {
                    Frame::Pong => (),
                    Frame::Exit { request_id, exit } => {
                        if let Some(tx) = pending.remove(&request_id) {
                            let result = match exit {
                                Exit::Success { value } => Ok(value),
                                Exit::Failure { cause } => Err(anyhow::anyhow!("T3 RPC failed: {cause}")),
                            };
                            let _ = tx.try_send(result);
                        }
                    }
                    Frame::Chunk { request_id, values } => {
                        let Some(tx) = pending.get(&request_id) else { continue };
                        // Never drop part of a transcript silently or block other requests behind a slow view.
                        let mut tag = "Ack";
                        for value in values {
                            if tx.capacity() <= 1 || tx.try_send(Ok(value)).is_err() {
                                let _ = tx.try_send(Err(anyhow::anyhow!("T3 stream lagged; reopen the thread")));
                                pending.remove(&request_id);
                                tag = "Interrupt";
                                break;
                            }
                        }
                        write(&mut socket, json!({"_tag":tag,"requestId":request_id})).await?;
                    }
                }
            }
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "_tag", rename_all_fields = "camelCase")]
enum Frame {
    Pong,
    Chunk {
        request_id: String,
        values: Vec<Value>,
    },
    Exit {
        request_id: String,
        exit: Exit,
    },
}

#[derive(Deserialize)]
#[serde(tag = "_tag")]
enum Exit {
    Success { value: Value },
    Failure { cause: Value },
}
