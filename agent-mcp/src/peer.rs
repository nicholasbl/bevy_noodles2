use std::{io, path::Path, process::Stdio, time::Duration};

use serde::Deserialize;
use serde_json::{Map, Value, json};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    process::{ChildStdin, ChildStdout, Command},
    sync::{mpsc, oneshot},
    task::JoinHandle,
    time::timeout,
};

const MAX_REQUEST_BYTES: usize = 64 * 1024;
const MAX_REPLY_BYTES: u64 = 8 * 1024 * 1024;
const REPLY_TIMEOUT: Duration = Duration::from_secs(30);

struct Request {
    method: &'static str,
    arguments: Map<String, Value>,
    answer: oneshot::Sender<Result<Value, String>>,
}

#[derive(Clone)]
pub(crate) struct Peer(mpsc::Sender<Request>);

impl Peer {
    pub(crate) fn launch(
        executable: &Path,
        connection_flag: &str,
        target: &str,
        output: &Path,
    ) -> io::Result<(Self, JoinHandle<()>)> {
        let mut child = Command::new(executable)
            .arg(connection_flag)
            .arg(target)
            .arg("--output")
            .arg(output)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .kill_on_drop(true)
            .spawn()?;
        let mut input = child.stdin.take().expect("piped stdin");
        let mut output = BufReader::new(child.stdout.take().expect("piped stdout"));
        let (send, mut requests) = mpsc::channel::<Request>(8);
        let worker = tokio::spawn(async move {
            let mut id = 0;
            while let Some(request) = requests.recv().await {
                if request.answer.is_closed() {
                    continue;
                }
                id += 1;
                let mut line = json!({
                    "jsonrpc":"2.0","id":id,"method":request.method,"params":request.arguments,
                })
                .to_string()
                .into_bytes();
                line.push(b'\n');
                if line.len() > MAX_REQUEST_BYTES {
                    let _ = request
                        .answer
                        .send(Err("Tool arguments exceed 64 KiB".into()));
                    continue;
                }
                let result =
                    timeout(REPLY_TIMEOUT, exchange(&mut input, &mut output, line, id)).await;
                match result {
                    Ok(Ok(reply)) => {
                        let _ = request.answer.send(reply);
                    }
                    Ok(Err(error)) => {
                        let _ = request.answer.send(Err(format!("Agent peer: {error}")));
                        break;
                    }
                    Err(_) => {
                        let _ = request
                            .answer
                            .send(Err("Agent peer reply timed out".into()));
                        break;
                    }
                }
            }
            drop(requests);
            drop(input);
            if timeout(Duration::from_secs(2), child.wait()).await.is_err() {
                let _ = child.kill().await;
            }
        });
        Ok((Self(send), worker))
    }

    pub(crate) async fn call(
        &self,
        method: &'static str,
        arguments: Map<String, Value>,
    ) -> Result<Value, String> {
        let (answer, receive) = oneshot::channel();
        self.0
            .try_send(Request {
                method,
                arguments,
                answer,
            })
            .map_err(|error| match error {
                mpsc::error::TrySendError::Full(_) => "Agent peer request queue is full",
                mpsc::error::TrySendError::Closed(_) => "Agent peer has stopped",
            })?;
        receive
            .await
            .map_err(|_| "Agent peer stopped before replying")?
    }
}

#[derive(Deserialize)]
struct Reply {
    jsonrpc: String,
    id: u64,
    #[serde(flatten)]
    body: ReplyBody,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum ReplyBody {
    Success { result: Value },
    Failure { error: RpcError },
}

#[derive(Deserialize)]
struct RpcError {
    code: i32,
    message: String,
}

async fn exchange(
    input: &mut ChildStdin,
    output: &mut BufReader<ChildStdout>,
    request: Vec<u8>,
    id: u64,
) -> io::Result<Result<Value, String>> {
    input.write_all(&request).await?;
    input.flush().await?;
    let mut line = Vec::new();
    let length = output
        .take(MAX_REPLY_BYTES + 1)
        .read_until(b'\n', &mut line)
        .await?;
    if length == 0 {
        return Err(io::Error::new(
            io::ErrorKind::UnexpectedEof,
            "response pipe closed",
        ));
    }
    if length as u64 > MAX_REPLY_BYTES || line.last() != Some(&b'\n') {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid response line length",
        ));
    }
    let reply: Reply = serde_json::from_slice(&line)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if reply.jsonrpc != "2.0" || reply.id != id {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "response did not match the request",
        ));
    }
    Ok(match reply.body {
        ReplyBody::Success { result } => Ok(result),
        ReplyBody::Failure { error } => Err(format!("{} ({})", error.message, error.code)),
    })
}
