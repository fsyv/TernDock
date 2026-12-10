use std::collections::{HashSet, VecDeque};

use russh::client::{self, AuthResult};
use russh::keys::{Certificate, Error, PrivateKey, PublicKey, agent::AgentIdentity};
use tokio::time::timeout;

use super::{Address, Agent, Host, addresses, connect_agent, expand_path};
use crate::ssh::{HostVerifier, SshOptions, auth::keys::read_key_file};

pub(in crate::ssh) struct Authentication {
    routes: Option<Vec<Address>>,
    active: Option<Agent>,
    remaining: VecDeque<AgentIdentity>,
    failure: Option<&'static str>,
}

impl Authentication {
    pub(in crate::ssh) fn new(options: &SshOptions, method: &str) -> Self {
        let enabled = method != "password" && options.use_ssh_agent.unwrap_or(method == "auto");
        let routes = enabled
            .then(|| addresses(options.identity_agent.as_deref(), &host(options), false))
            .filter(|routes| !routes.is_empty());
        Self {
            routes,
            active: None,
            remaining: VecDeque::new(),
            failure: None,
        }
    }

    pub(in crate::ssh) fn available(&self) -> bool {
        self.routes.is_some() || !self.remaining.is_empty()
    }

    pub(in crate::ssh) fn failure(&self) -> Option<&'static str> {
        self.failure
    }

    pub(in crate::ssh) async fn next(
        &mut self,
        ssh: &mut client::Handle<HostVerifier>,
        options: &SshOptions,
        limit: std::time::Duration,
    ) -> Result<Option<AuthResult>, String> {
        if let Some(routes) = self.routes.take() {
            let Some((_, agent, identities)) =
                connect_agent(&routes, ssh.agent_session_binding(), false).await
            else {
                self.failure = Some("SSH Agent socket not connectable");
                return Ok(None);
            };
            let selectors = preferred_identities(options).await;
            let strict = options.identities_only == Some(true);
            let certificate_only = options.auth_method.as_deref() == Some("certificate");
            self.remaining = select(identities, &selectors, strict, certificate_only);
            if self.remaining.is_empty() {
                self.failure = Some(if strict {
                    "No SSH Agent identities match the selected keys"
                } else {
                    "SSH Agent has no usable identities"
                });
                return Ok(None);
            }
            self.active = Some(agent);
        }
        let Some(agent) = self.active.as_mut() else {
            return Ok(None);
        };
        let Some(identity) = self.remaining.pop_front() else {
            return Ok(None);
        };
        let hash = timeout(limit, ssh.best_supported_rsa_hash())
            .await
            .map_err(|_| "SSH server did not respond to signature negotiation")?
            .map_err(crate::ssh::message)?
            .flatten();
        let result = timeout(limit, async {
            match identity {
                AgentIdentity::PublicKey { key, .. } => {
                    ssh.authenticate_publickey_with(&options.username, key, hash, agent)
                        .await
                }
                AgentIdentity::Certificate { certificate, .. } => {
                    ssh.authenticate_certificate_with(&options.username, certificate, hash, agent)
                        .await
                }
            }
        })
        .await
        .map_err(|_| "SSH Agent authentication timed out")?;
        match result {
            Ok(auth) => Ok(Some(auth)),
            Err(error) => {
                // The library abandons the pending signature on agent failure.
                // Re-open the agent only for a new authentication attempt.
                self.failure = Some("SSH Agent could not sign the selected identity");
                if !matches!(error, russh::AgentAuthError::Key(Error::AgentFailure)) {
                    self.remaining.clear();
                }
                Ok(None)
            }
        }
    }
}

pub(super) fn host(options: &SshOptions) -> Host<'_> {
    Host {
        hostname: options.hostname.trim(),
        port: options.port,
        username: options.username.trim(),
    }
}

fn fingerprint(text: &str) -> Option<Vec<u8>> {
    let text = text.trim();
    Certificate::from_openssh(text)
        .ok()
        .and_then(|cert| cert.to_bytes().ok())
        .or_else(|| {
            PublicKey::from_openssh(text)
                .ok()
                .and_then(|key| key.to_bytes().ok())
        })
}

fn blob(identity: &AgentIdentity) -> Option<Vec<u8>> {
    match identity {
        AgentIdentity::PublicKey { key, .. } => key.to_bytes().ok(),
        AgentIdentity::Certificate { certificate, .. } => certificate.to_bytes().ok(),
    }
}

async fn preferred_identities(options: &SshOptions) -> HashSet<Vec<u8>> {
    let mut result: HashSet<_> = options
        .agent_public_keys
        .iter()
        .filter_map(|entry| fingerprint(entry))
        .collect();
    if let Some(key) = options
        .extra
        .get("publicKey")
        .and_then(serde_json::Value::as_str)
        .and_then(fingerprint)
    {
        result.insert(key);
    }
    if let Some(cert) = options.certificate.as_deref().and_then(fingerprint) {
        result.insert(cert);
    }
    for configured in &options.identity_file_paths {
        let path = expand_path(configured.trim(), &host(options));
        let mut public_path = path.as_os_str().to_owned();
        let already_public = path
            .extension()
            .is_some_and(|extension| extension.eq_ignore_ascii_case("pub"));
        if !already_public {
            public_path.push(".pub");
        }
        let key = read_key_file(std::path::Path::new(&public_path))
            .await
            .ok()
            .and_then(|text| fingerprint(&text));
        if let Some(key) = key {
            result.insert(key);
        } else if !already_public
            && let Ok(data) = read_key_file(&path).await
            && let Ok(key) = PrivateKey::from_openssh(&data)
            && let Ok(bytes) = key.public_key().to_bytes()
        {
            result.insert(bytes);
        }
        if !already_public {
            let mut cert_path = path.as_os_str().to_owned();
            cert_path.push("-cert.pub");
            if let Some(cert) = read_key_file(std::path::Path::new(&cert_path))
                .await
                .ok()
                .and_then(|text| fingerprint(&text))
            {
                result.insert(cert);
            }
        }
    }
    result
}

fn select(
    identities: Vec<AgentIdentity>,
    preferred: &HashSet<Vec<u8>>,
    strict: bool,
    certificate_only: bool,
) -> VecDeque<AgentIdentity> {
    let mut matched = VecDeque::new();
    let mut others = VecDeque::new();
    for identity in identities {
        if certificate_only && !matches!(&identity, AgentIdentity::Certificate { .. }) {
            continue;
        }
        if blob(&identity).is_some_and(|bytes| preferred.contains(&bytes)) {
            matched.push_back(identity);
        } else if !strict {
            others.push_back(identity);
        }
    }
    matched.append(&mut others);
    matched
}
