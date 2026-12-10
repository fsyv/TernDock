use std::sync::Arc;

use serde::Deserialize;
use serde_json::{Value, json};
use tauri::{Manager, WebviewWindow, ipc::Channel};

pub(crate) use super::proxy::Stream;
use super::{
    SshOptions, SshSessions, TerminalEvent, Transport, authenticate, message, port_forward, proxy,
    route,
};

#[derive(Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
pub(crate) struct Route {
    #[serde(alias = "proxyConfig")]
    proxy: Option<proxy::Proxy>,
    jump_hosts: Vec<Value>,
    known_hosts: Vec<Value>,
    verify_host_keys: Option<bool>,
    tunnel_via_host_ssh: bool,
    ssh_tunnel_config: Option<Value>,
    tunnel_target_host: Option<String>,
}

pub(crate) struct Dialed {
    pub stream: Box<dyn Stream>,
    pub address: String,
    _transport: Option<Arc<Transport>>,
}

impl Dialed {
    pub(crate) fn into_stream_and_keepalive(self) -> (Box<dyn Stream>, impl Send) {
        (self.stream, self._transport)
    }
}

impl Route {
    fn companion(&self) -> Option<&Value> {
        self.ssh_tunnel_config
            .as_ref()
            .filter(|_| self.tunnel_via_host_ssh)
    }

    pub(crate) fn direct(&self) -> bool {
        self.companion().is_none()
            && self.jump_hosts.is_empty()
            && !self.proxy.as_ref().is_some_and(proxy::Proxy::usable)
    }

    pub(crate) fn hops(&self) -> usize {
        self.companion()
            .and_then(|companion| companion["jumpHosts"].as_array())
            .map_or(self.jump_hosts.len(), Vec::len)
            + usize::from(self.companion().is_some())
    }

    fn ssh_endpoint(
        &self,
        hostname: &str,
        session_id: &str,
    ) -> Result<Option<(SshOptions, String)>, String> {
        let companion = self.companion();
        let Some(ending_hop) = companion.or_else(|| self.jump_hosts.last()) else {
            return Ok(None);
        };
        let mut hop = ending_hop
            .as_object()
            .cloned()
            .ok_or("Invalid SSH tunnel configuration")?;
        hop.entry("hostname").or_insert_with(|| json!(hostname));
        if hop
            .get("username")
            .and_then(Value::as_str)
            .is_none_or(|username| username.trim().is_empty())
        {
            hop.insert("username".into(), json!("root"));
        }
        let mut options: SshOptions =
            serde_json::from_value(Value::Object(hop)).map_err(message)?;
        options.session_id = session_id.into();
        options.verify_host_keys = self.verify_host_keys.or(options.verify_host_keys);
        if !self.known_hosts.is_empty() {
            options.known_hosts =
                serde_json::from_value(json!(self.known_hosts)).map_err(message)?;
        }
        if companion.is_none() {
            options.jump_hosts = self.jump_hosts[..self.jump_hosts.len() - 1].to_vec();
        } else if companion
            .and_then(|companion| companion["jumpHosts"].as_array())
            .is_none()
        {
            options.jump_hosts.clone_from(&self.jump_hosts);
        }
        if !options.proxy.as_ref().is_some_and(proxy::Proxy::usable) {
            options.proxy.clone_from(&self.proxy);
        }
        options.agent_forwarding = Some(false);
        options.validate()?;
        let target = if companion.is_some() {
            self.tunnel_target_host
                .as_deref()
                .filter(|target| !target.trim().is_empty())
                .unwrap_or("127.0.0.1")
        } else {
            hostname
        };
        Ok(Some((options, proxy::unbracket(target.trim()).to_owned())))
    }

    pub(crate) fn system_forward(
        &self,
        tunnel_id: String,
        hostname: &str,
        port: u16,
    ) -> Result<Option<port_forward::StartOptions>, String> {
        Ok(self
            .ssh_endpoint(hostname, &tunnel_id)?
            .map(|(options, target)| {
                port_forward::StartOptions::desktop(tunnel_id, options, target, port)
            }))
    }

    pub(crate) async fn dial(
        &self,
        window: &WebviewWindow,
        output: &Channel<TerminalEvent>,
        session_id: &str,
        hostname: &str,
        port: u16,
    ) -> Result<Dialed, String> {
        if let Some((options, target)) = self.ssh_endpoint(hostname, session_id)? {
            let endpoint = port_forward::endpoint_key(
                &options,
                &route::fingerprint(options.proxy.as_ref(), &options.jump_hosts),
            )
            .await;
            let ssh = window.state::<SshSessions>();
            let terminal = ssh
                .sessions
                .lock()
                .unwrap()
                .values()
                .filter(|session| !*session.stop.borrow())
                .filter_map(|session| session.transport.get())
                .find(|transport| {
                    transport.endpoint == endpoint
                        && !transport.single_channel
                        && !transport.connection.is_closed()
                        && !transport.abort.is_cancelled()
                })
                .cloned();
            let transport = match terminal.or_else(|| {
                window
                    .state::<port_forward::PortForwards>()
                    .reusable(&endpoint)
            }) {
                Some(transport) => transport,
                None => authenticate(window.clone(), options, output.clone(), "external").await?,
            };
            let stream = transport
                .connection
                .channel_open_direct_tcpip(&target, u32::from(port), "127.0.0.1", 0)
                .await
                .map_err(message)?
                .into_stream();
            return Ok(Dialed {
                stream: Box::new(stream),
                address: proxy::format_address(&target, port),
                _transport: Some(transport),
            });
        }

        if let Some(proxy) = self.proxy.as_ref().filter(|proxy| proxy.usable()) {
            return Ok(Dialed {
                stream: proxy.connect(hostname, port).await?,
                address: proxy::format_address(hostname, port),
                _transport: None,
            });
        }
        let stream = proxy::direct(hostname, port).await?;
        let address = stream
            .peer_addr()
            .map(|addr| addr.to_string())
            .unwrap_or_else(|_| proxy::format_address(hostname, port));
        Ok(Dialed {
            stream: Box::new(stream),
            address,
            _transport: None,
        })
    }
}

pub(crate) fn cancel_prompts(window: &WebviewWindow, session_id: &str) {
    let sessions = window.state::<SshSessions>();
    sessions.cancel_host_keys(window.label(), session_id);
}
