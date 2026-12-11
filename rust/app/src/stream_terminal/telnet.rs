const IAC: u8 = 255;
const SE: u8 = 240;
const SB: u8 = 250;
const WILL: u8 = 251;
const WONT: u8 = 252;
const DO: u8 = 253;
const DONT: u8 = 254;
const ECHO: u8 = 1;
const SGA: u8 = 3;
const TERMINAL_TYPE: u8 = 24;
const NAWS: u8 = 31;
const MAX_SUBNEGOTIATION: usize = 64 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct EchoMode {
    pub remote_echo: bool,
    pub local_echo: bool,
}

impl Default for EchoMode {
    fn default() -> Self {
        Self {
            remote_echo: true,
            local_echo: false,
        }
    }
}

#[derive(Default)]
enum Frame {
    #[default]
    Data,
    Command,
    Option(u8),
    SubOption,
    SubData {
        option: u8,
        payload: Vec<u8>,
        escaped: bool,
    },
}

#[derive(Default)]
pub struct Received {
    pub data: Vec<u8>,
    pub reply: Vec<u8>,
    pub echo: Option<EchoMode>,
}

pub struct Protocol {
    active: bool,
    frame: Frame,
    local: [bool; 256],
    remote: [bool; 256],
    requested_local: [bool; 256],
    requested_remote: [bool; 256],
    dimensions: (u16, u16),
    echo: EchoMode,
}

impl Protocol {
    pub fn new(cols: u16, rows: u16) -> Self {
        Self {
            active: false,
            frame: Frame::Data,
            local: [false; 256],
            remote: [false; 256],
            requested_local: [false; 256],
            requested_remote: [false; 256],
            dimensions: (cols, rows),
            echo: EchoMode::default(),
        }
    }

    pub fn receive(&mut self, bytes: &[u8]) -> Result<Received, &'static str> {
        let mut result = Received::default();
        if !self.active {
            if !bytes.contains(&IAC) {
                result.data.extend_from_slice(bytes);
                return Ok(result);
            }
            self.active = true;
            self.requested_remote[usize::from(SGA)] = true;
            self.requested_local[usize::from(TERMINAL_TYPE)] = true;
            self.requested_local[usize::from(NAWS)] = true;
            result
                .reply
                .extend([IAC, DO, SGA, IAC, WILL, TERMINAL_TYPE, IAC, WILL, NAWS]);
        }
        let initial_echo = self.echo;
        for &byte in bytes {
            self.frame = match std::mem::take(&mut self.frame) {
                Frame::Data if byte == IAC => Frame::Command,
                Frame::Data => {
                    result.data.push(byte);
                    Frame::Data
                }
                Frame::Command => match byte {
                    IAC => {
                        result.data.push(IAC);
                        Frame::Data
                    }
                    SB => Frame::SubOption,
                    WILL | WONT | DO | DONT => Frame::Option(byte),
                    _ => Frame::Data,
                },
                Frame::Option(command) => {
                    self.negotiate(command, byte, &mut result.reply);
                    Frame::Data
                }
                Frame::SubOption => Frame::SubData {
                    option: byte,
                    payload: Vec::new(),
                    escaped: false,
                },
                Frame::SubData {
                    option,
                    payload,
                    escaped: true,
                } if byte == SE => {
                    if option == TERMINAL_TYPE && payload.first() == Some(&1) {
                        subnegotiation(&mut result.reply, TERMINAL_TYPE, b"\0XTERM-256COLOR");
                    }
                    Frame::Data
                }
                Frame::SubData {
                    option,
                    mut payload,
                    escaped,
                } => {
                    if payload.len() >= MAX_SUBNEGOTIATION {
                        return Err("Telnet subnegotiation exceeds the size limit");
                    }
                    if escaped {
                        payload.push(IAC);
                        if byte != IAC {
                            payload.push(byte);
                        }
                    } else if byte != IAC {
                        payload.push(byte);
                    }
                    Frame::SubData {
                        option,
                        payload,
                        escaped: !escaped && byte == IAC,
                    }
                }
            };
        }
        if initial_echo != self.echo {
            result.echo = Some(self.echo);
        }
        Ok(result)
    }

    fn negotiate(&mut self, command: u8, option: u8, reply: &mut Vec<u8>) {
        let index = usize::from(option);
        let was_local = self.local[index];
        let was_remote = self.remote[index];
        let acknowledged = match command {
            WILL | WONT => std::mem::take(&mut self.requested_remote[index]),
            _ => std::mem::take(&mut self.requested_local[index]),
        };
        match command {
            WILL => {
                let supported = matches!(option, SGA | ECHO);
                if supported {
                    self.remote[index] = true;
                }
                if option == ECHO {
                    self.echo.remote_echo = true;
                    if was_local {
                        self.local[index] = false;
                        self.echo.local_echo = false;
                        reply.extend([IAC, WONT, ECHO]);
                    }
                }
                if !acknowledged && (!supported || !was_remote) {
                    reply.extend([IAC, if supported { DO } else { DONT }, option]);
                }
            }
            WONT => {
                self.remote[index] = false;
                if option == ECHO {
                    self.echo.remote_echo = false;
                }
                if !acknowledged && was_remote {
                    reply.extend([IAC, DONT, option]);
                }
            }
            DO => {
                let supported = matches!(option, NAWS | ECHO | TERMINAL_TYPE | SGA);
                if supported {
                    self.local[index] = true;
                }
                if !acknowledged && (!supported || !was_local) {
                    reply.extend([IAC, if supported { WILL } else { WONT }, option]);
                }
                if supported && !was_local {
                    if option == NAWS {
                        self.write_size(reply);
                    } else if option == ECHO {
                        self.echo.local_echo = true;
                    }
                }
            }
            DONT => {
                self.local[index] = false;
                if option == ECHO && was_local {
                    self.echo.local_echo = false;
                }
                if !acknowledged && was_local {
                    reply.extend([IAC, WONT, option]);
                }
            }
            _ => {}
        }
    }

    fn write_size(&self, reply: &mut Vec<u8>) {
        if self.local[usize::from(NAWS)] {
            let (cols, rows) = self.dimensions;
            let [col_hi, col_lo] = cols.to_be_bytes();
            let [row_hi, row_lo] = rows.to_be_bytes();
            subnegotiation(reply, NAWS, &[col_hi, col_lo, row_hi, row_lo]);
        }
    }

    pub fn resize(&mut self, cols: u16, rows: u16) -> Vec<u8> {
        self.dimensions = (cols, rows);
        let mut reply = Vec::new();
        self.write_size(&mut reply);
        reply
    }

    pub fn input(&self, bytes: &[u8]) -> Vec<u8> {
        let mut output = Vec::with_capacity(bytes.len());
        if self.active {
            escape(&mut output, bytes);
        } else {
            output.extend_from_slice(bytes);
        }
        output
    }
}

fn escape(output: &mut Vec<u8>, bytes: &[u8]) {
    for &byte in bytes {
        output.push(byte);
        if byte == IAC {
            output.push(IAC);
        }
    }
}

fn subnegotiation(output: &mut Vec<u8>, option: u8, bytes: &[u8]) {
    output.extend([IAC, SB, option]);
    escape(output, bytes);
    output.extend([IAC, SE]);
}

pub fn normalize_newlines(data: &str) -> String {
    let mut output = String::with_capacity(data.len());
    let mut chars = data.chars().peekable();
    let mut previous = None;
    while let Some(character) = chars.next() {
        if character == '\n' && previous != Some('\r') {
            output.push('\r');
        }
        output.push(character);
        if character == '\r' && !matches!(chars.peek(), Some('\n' | '\0')) {
            output.push('\n');
        }
        previous = Some(character);
    }
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_frames_keep_raw_data_and_escape_window_size() {
        let mut telnet = Protocol::new(255, 24);
        assert!(telnet.receive(b"raw").unwrap().reply.is_empty());
        assert_eq!(
            telnet.receive(&[IAC]).unwrap().reply,
            [IAC, DO, SGA, IAC, WILL, TERMINAL_TYPE, IAC, WILL, NAWS]
        );
        assert!(telnet.receive(&[DO]).unwrap().reply.is_empty());
        assert_eq!(
            telnet.receive(&[NAWS]).unwrap().reply,
            [IAC, SB, NAWS, 0, IAC, IAC, 0, 24, IAC, SE]
        );
        assert_eq!(
            telnet.resize(80, 24),
            [IAC, SB, NAWS, 0, 80, 0, 24, IAC, SE]
        );
        assert_eq!(telnet.receive(&[IAC, IAC, b'x']).unwrap().data, [IAC, b'x']);
        assert_eq!(telnet.input(&[IAC]), [IAC, IAC]);
    }

    #[test]
    fn terminal_type_response_follows_split_subnegotiation() {
        let mut telnet = Protocol::new(80, 24);
        let _ = telnet.receive(&[IAC, SB, TERMINAL_TYPE, 1, IAC]).unwrap();
        assert_eq!(
            telnet.receive(&[SE]).unwrap().reply,
            b"\xff\xfa\x18\x00XTERM-256COLOR\xff\xf0"
        );
        assert_eq!(
            normalize_newlines("a\rb\nc\r\nd\r\0"),
            "a\r\nb\r\nc\r\nd\r\0"
        );
    }
}
