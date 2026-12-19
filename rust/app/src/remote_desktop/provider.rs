//! Built-in canvas transports. Only these implementations receive access to
//! the authenticated loopback socket. Extension IDs are never dialled here.
use super::{Session, Socket, rdp, vnc};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Provider {
    Rdp,
    Vnc,
}

impl Provider {
    pub(super) fn resolve(id: &str) -> Option<Self> {
        if id.eq_ignore_ascii_case("rdp") {
            Some(Self::Rdp)
        } else if id.eq_ignore_ascii_case("vnc") {
            Some(Self::Vnc)
        } else {
            None
        }
    }

    pub(super) fn port(self, configured: Option<u16>) -> u16 {
        configured.filter(|port| *port > 0).unwrap_or(match self {
            Self::Rdp => 3389,
            Self::Vnc => 5900,
        })
    }

    pub(super) async fn run(self, ws: &mut Socket, session: &Session) -> Result<(), String> {
        match self {
            Self::Rdp => rdp::run(ws, session).await,
            Self::Vnc => vnc::run(ws, session).await,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::Provider;

    #[test]
    fn canvas_route_requires_a_recognized_provider() {
        for (name, default) in [("RdP", 3389), ("VNC", 5900)] {
            let provider = Provider::resolve(name).unwrap();
            assert_eq!(provider.port(None), default);
            assert_eq!(provider.port(Some(0)), default);
            assert_eq!(provider.port(Some(12345)), 12345);
        }
        for name in ["", "rdp2", "sunshine", "plugin:example.vnc", "ssh"] {
            assert!(Provider::resolve(name).is_none());
        }
    }
}
