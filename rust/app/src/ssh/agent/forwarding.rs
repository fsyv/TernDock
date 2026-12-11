use std::sync::{Arc, Mutex};
use std::time::Duration;

use russh::{Channel, ChannelMsg, ChannelOpenFailure, client, keys::agent::AgentSessionBinding};
use tokio::sync::{Semaphore, watch};
use tokio::time::timeout;

use super::{Address, authentication::host, connect_agent};
use crate::ssh::SshOptions;

pub(in crate::ssh) struct Forwarder {
    routes: Vec<Address>,
    active: Mutex<Option<Running>>,
    channels: Arc<Semaphore>,
}

struct Running {
    count: usize,
    address: Address,
    binding: Option<AgentSessionBinding>,
    closed: watch::Sender<bool>,
}

pub(in crate::ssh) struct Lease(Arc<Forwarder>);

impl Drop for Lease {
    fn drop(&mut self) {
        let mut active = self.0.active.lock().unwrap();
        if let Some(running) = active.as_mut() {
            running.count -= 1;
            if running.count == 0 {
                running.closed.send_replace(true);
                *active = None;
            }
        }
    }
}

pub(in crate::ssh) fn requested(options: &SshOptions) -> Vec<Address> {
    if options.agent_forwarding == Some(true) {
        super::addresses(options.identity_agent.as_deref(), &host(options), true)
    } else {
        Vec::new()
    }
}

impl Forwarder {
    pub(in crate::ssh) fn new(routes: Vec<Address>) -> Self {
        Self {
            routes,
            active: Mutex::new(None),
            channels: Arc::new(Semaphore::new(16)),
        }
    }

    pub(in crate::ssh) fn matches(&self, options: &SshOptions) -> bool {
        self.routes == requested(options)
    }

    async fn retain(self: &Arc<Self>, binding: Option<&AgentSessionBinding>) -> Option<Lease> {
        {
            let mut active = self.active.lock().unwrap();
            if let Some(running) = active.as_mut() {
                running.count += 1;
                return Some(Lease(self.clone()));
            }
        }
        let (address, _, _) = connect_agent(&self.routes, binding, false).await?;
        let mut active = self.active.lock().unwrap();
        let running = active.get_or_insert_with(|| Running {
            count: 0,
            address,
            binding: binding.cloned(),
            closed: watch::channel(false).0,
        });
        running.count += 1;
        Some(Lease(self.clone()))
    }

    pub(in crate::ssh) async fn request(
        self: &Arc<Self>,
        channel: &mut Channel<client::Msg>,
        binding: Option<&AgentSessionBinding>,
    ) -> Option<Lease> {
        let lease = self.retain(binding).await?;
        let accepted = timeout(Duration::from_secs(4), async {
            channel.agent_forward(true).await?;
            match channel.wait().await {
                Some(ChannelMsg::Success) => Ok(true),
                _ => Ok(false),
            }
        })
        .await;
        matches!(accepted, Ok(Ok::<_, russh::Error>(true))).then_some(lease)
    }

    pub(in crate::ssh) async fn incoming(
        &self,
        channel: Channel<client::Msg>,
        reply: client::ChannelOpenHandle,
    ) {
        let parameters = self.active.lock().unwrap().as_ref().map(|running| {
            (
                running.address.clone(),
                running.binding.clone(),
                running.closed.subscribe(),
            )
        });
        let Some((address, binding, mut closed)) = parameters else {
            reply
                .reject(ChannelOpenFailure::AdministrativelyProhibited)
                .await;
            return;
        };
        let Ok(permit) = self.channels.clone().try_acquire_owned() else {
            reply.reject(ChannelOpenFailure::ResourceShortage).await;
            return;
        };
        tauri::async_runtime::spawn(async move {
            let _permit = permit;
            let agent = tokio::select! {
                biased;
                _ = closed.wait_for(|closed| *closed) => None,
                agent = address.bound(binding.as_ref(), true) => agent.ok(),
            };
            let Some(agent) = agent else {
                reply
                    .reject(ChannelOpenFailure::AdministrativelyProhibited)
                    .await;
                return;
            };
            reply.accept().await;
            let mut local = agent.into_inner();
            let mut remote = channel.into_stream();
            tokio::select! {
                biased;
                _ = closed.wait_for(|closed| *closed) => {}
                _ = tokio::io::copy_bidirectional(&mut local, &mut remote) => {}
            };
        });
    }
}
