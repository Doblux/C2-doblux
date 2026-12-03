use std::net::SocketAddr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use tokio::io::AsyncReadExt;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, mpsc};
use tokio::task::JoinSet;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ConnId(pub u64);

#[derive(Debug)]
pub enum ConnEvent {
    Connected {
        id: ConnId,
        peer: SocketAddr,
        writer: tokio::net::tcp::OwnedWriteHalf,
    },
    Disconnected {
        id: ConnId,
        peer: SocketAddr,
    },
    Output {
        id: ConnId,
        data: Vec<u8>,
    },
}

pub async fn listen(
    address: &str,
    tx: mpsc::Sender<ConnEvent>,
    max_connections: usize,
) -> Result<(), Box<dyn std::error::Error + Send + Sync>> {
    let listener = TcpListener::bind(address).await?;
    let limiter = Arc::new(Semaphore::new(max_connections.max(1)));
    let next_id = AtomicU64::new(1);
    let mut tasks: JoinSet<()> = JoinSet::new();
    let mut backoff = Duration::from_millis(5);

    loop {
        // Drenamos tareas finalizadas sin bloquear el loop
        while tasks.try_join_next().is_some() {}

        let permit = match limiter.clone().acquire_owned().await {
            Ok(p) => p,
            Err(_) => break,
        };

        let (socket, peer) = match listener.accept().await {
            Ok(pair) => {
                backoff = Duration::from_millis(5);
                pair
            }
            Err(e) => {
                eprintln!("[conn] error en accept: {e}");
                drop(permit);
                tokio::time::sleep(backoff).await;
                backoff = (backoff * 2).min(Duration::from_secs(1));
                continue;
            }
        };

        let _ = socket.set_nodelay(true);
        let id = ConnId(next_id.fetch_add(1, Ordering::Relaxed));
        let (mut reader, writer) = socket.into_split();

        if tx
            .send(ConnEvent::Connected { id, peer, writer })
            .await
            .is_err()
        {
            break;
        }

        let tx_clone = tx.clone();

        tasks.spawn(async move {
            let _permit = permit;
            // 16 KB reduce syscalls en outputs medianos/grandes sin gastar demasiada RAM por cliente
            let mut buf = vec![0u8; 16384];

            loop {
                match reader.read(&mut buf).await {
                    Ok(0) => break,
                    Ok(n) => {
                        let data = buf[..n].to_vec();
                        if tx_clone.send(ConnEvent::Output { id, data }).await.is_err() {
                            break;
                        }
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }

            let _ = tx_clone.send(ConnEvent::Disconnected { id, peer }).await;
        });
    }

    let drain = async {
        while tasks.join_next().await.is_some() {}
    };
    let _ = tokio::time::timeout(Duration::from_secs(5), drain).await;

    Ok(())
}