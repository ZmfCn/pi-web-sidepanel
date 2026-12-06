use crate::local::{LocalSocket, uid};
use browser_chat_protocol::{
    self as wire, BrowserReply, ErrorCode, Hello, IO_TIMEOUT, Operation, Output, READ_TIMEOUT,
    ServiceMessage, VERSION,
};
use std::{
    io,
    sync::{Arc, Mutex},
};
use tokio::{
    io::AsyncReadExt,
    net::UnixStream,
    signal::unix::{SignalKind, signal},
    sync::{Semaphore, mpsc, oneshot},
    time::timeout,
};

#[derive(Clone, Default)]
struct Broker(Arc<Mutex<State>>);

#[derive(Default)]
struct State {
    sequence: u64,
    panel: Option<Panel>,
    pending: Option<Pending>,
}

struct Panel {
    generation: u64,
    send: mpsc::Sender<ServiceMessage>,
}

struct Pending {
    id: String,
    result: oneshot::Sender<BrowserReply>,
}

struct PanelGuard(Broker, u64);

impl Drop for PanelGuard {
    fn drop(&mut self) {
        let mut state = self.0.0.lock().unwrap();
        if state.panel.as_ref().is_some_and(|p| p.generation == self.1) {
            state.panel = None;
            state.pending = None;
        }
    }
}

struct ReadGuard(Broker, String);

impl Drop for ReadGuard {
    fn drop(&mut self) {
        let mut state = self.0.0.lock().unwrap();
        if state.pending.as_ref().is_some_and(|p| p.id == self.1) {
            state.pending = None;
            if let Some(panel) = &state.panel {
                let _ = panel
                    .send
                    .try_send(ServiceMessage::Cancel { id: self.1.clone() });
            }
        }
    }
}

impl Broker {
    fn attach(&self) -> Option<(PanelGuard, mpsc::Receiver<ServiceMessage>)> {
        let mut state = self.0.lock().unwrap();
        if state.panel.is_some() {
            return None;
        }
        let (send, receive) = mpsc::channel(4);
        state.sequence += 1;
        let generation = state.sequence;
        state.panel = Some(Panel { generation, send });
        Some((PanelGuard(self.clone(), generation), receive))
    }

    fn read(
        &self,
        operation: Operation,
    ) -> Result<(ReadGuard, oneshot::Receiver<BrowserReply>), ErrorCode> {
        let mut state = self.0.lock().unwrap();
        if state.pending.is_some() {
            return Err(ErrorCode::Busy);
        }
        state.sequence += 1;
        let id = state.sequence.to_string();
        let panel = state.panel.as_ref().ok_or(ErrorCode::NoPanel)?;
        panel
            .send
            .try_send(ServiceMessage::Read {
                id: id.clone(),
                operation,
            })
            .map_err(|err| match err {
                mpsc::error::TrySendError::Full(_) => ErrorCode::Busy,
                mpsc::error::TrySendError::Closed(_) => ErrorCode::NoPanel,
            })?;
        let (result, receive) = oneshot::channel();
        state.pending = Some(Pending {
            id: id.clone(),
            result,
        });
        Ok((ReadGuard(self.clone(), id), receive))
    }

    fn receive(&self, generation: u64, reply: BrowserReply) {
        let mut state = self.0.lock().unwrap();
        if state
            .panel
            .as_ref()
            .is_some_and(|p| p.generation == generation)
            && state.pending.as_ref().is_some_and(|p| p.id == reply.id)
        {
            let _ = state.pending.take().unwrap().result.send(reply);
        }
    }

    fn status(&self) -> Output {
        Output::Status {
            service: true,
            panel: self.0.lock().unwrap().panel.is_some(),
        }
    }
}

async fn reply(stream: &mut UnixStream, output: Output) -> io::Result<()> {
    timeout(
        IO_TIMEOUT,
        wire::write(stream, &ServiceMessage::Reply { output }),
    )
    .await?
}

async fn handle(stream: &mut UnixStream, broker: Broker) -> io::Result<()> {
    let hello = timeout(IO_TIMEOUT, wire::read(stream)).await??;
    match hello {
        Hello::Client {
            version: VERSION,
            operation: Operation::Status,
        } => reply(stream, broker.status()).await,
        Hello::Client {
            version: VERSION,
            operation,
        } => {
            let (guard, result) = match broker.read(operation) {
                Ok(read) => read,
                Err(code) => return reply(stream, Output::error(code)).await,
            };
            let mut unexpected = [0];
            let output = tokio::select! {
                biased;
                _ = stream.read(&mut unexpected) => return Ok(()),
                result = timeout(READ_TIMEOUT, result) => match result {
                    Ok(Ok(reply)) => reply.result.into_output(operation),
                    Ok(Err(_)) => Output::error(ErrorCode::NoPanel),
                    Err(_) => Output::error(ErrorCode::Timeout),
                }
            };
            drop(guard);
            reply(stream, output).await
        }
        Hello::Browser { version: VERSION } => {
            let Some((guard, mut commands)) = broker.attach() else {
                return reply(stream, Output::error(ErrorCode::PanelTaken)).await;
            };
            timeout(
                IO_TIMEOUT,
                wire::write(stream, &ServiceMessage::Ready { version: VERSION }),
            )
            .await??;
            let (mut reader, mut writer) = stream.split();
            let incoming = async {
                loop {
                    let response = wire::read(&mut reader).await?;
                    broker.receive(guard.1, response);
                }
            };
            let outgoing = async {
                while let Some(message) = commands.recv().await {
                    timeout(IO_TIMEOUT, wire::write(&mut writer, &message)).await??;
                }
                Ok(())
            };
            tokio::select! { result = incoming => result, result = outgoing => result }
        }
        _ => reply(stream, Output::error(ErrorCode::Protocol)).await,
    }
}

pub async fn serve() -> io::Result<()> {
    let socket = LocalSocket::bind()?;
    let broker = Broker::default();
    let slots = Arc::new(Semaphore::new(32));
    let mut term = signal(SignalKind::terminate())?;
    let interrupt = tokio::signal::ctrl_c();
    tokio::pin!(interrupt);
    eprintln!("browser-chatd ready: {}", wire::socket_path()?.display());
    loop {
        tokio::select! {
            _ = term.recv() => return Ok(()),
            result = &mut interrupt => return result,
            connection = socket.listener.accept() => {
                let (mut stream, _) = connection?;
                if stream.peer_cred().map(|cred| cred.uid()).ok() != Some(uid()) { continue; }
                let Ok(permit) = slots.clone().try_acquire_owned() else { continue; };
                let broker = broker.clone();
                tokio::spawn(async move {
                    let _permit = permit;
                    // Connection failures are local to the peer; never log page content.
                    let _ = handle(&mut stream, broker).await;
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use browser_chat_protocol::BrowserResult;

    #[tokio::test]
    async fn one_panel_and_one_read_discarding_cancelled_replies() {
        let broker = Broker::default();
        let (panel, mut commands) = broker.attach().unwrap();
        assert!(broker.attach().is_none());
        let (first, _) = broker.read(Operation::Text).ok().unwrap();
        let ServiceMessage::Read { id: old, .. } = commands.recv().await.unwrap() else {
            panic!()
        };
        assert!(matches!(broker.read(Operation::Text), Err(ErrorCode::Busy)));
        drop(first);
        assert!(matches!(commands.recv().await, Some(ServiceMessage::Cancel { id }) if id == old));
        let (_second, mut result) = broker.read(Operation::Selection).ok().unwrap();
        let ServiceMessage::Read { id: new, .. } = commands.recv().await.unwrap() else {
            panic!()
        };
        broker.receive(
            panel.1,
            BrowserReply {
                id: old,
                result: BrowserResult::Error {
                    code: ErrorCode::NoText,
                },
            },
        );
        assert!(matches!(
            result.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));
        broker.receive(
            panel.1,
            BrowserReply {
                id: new,
                result: BrowserResult::Error {
                    code: ErrorCode::NoSelection,
                },
            },
        );
        assert!(matches!(
            result.await.unwrap().result,
            BrowserResult::Error {
                code: ErrorCode::NoSelection
            }
        ));
        drop(panel);
        assert!(broker.attach().is_some());
    }

    #[tokio::test]
    async fn disconnect_cancels_inflight_read() {
        let broker = Broker::default();
        let (panel, _commands) = broker.attach().unwrap();
        let (_guard, result) = broker.read(Operation::Text).ok().unwrap();
        drop(panel);
        assert!(result.await.is_err());
        assert!(matches!(
            broker.read(Operation::Text),
            Err(ErrorCode::NoPanel)
        ));
    }
}
