use regex::Regex;
use std::sync::LazyLock;
use std::time::{Duration, Instant};

static ANSI: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"\x1b(?:[@-Z\\-_]|\[[0-?]*[ -/]*[@-~]|\][^\x07]*(?:\x07|\x1b\\))")
        .expect("ANSI pattern")
});
static LAST_LOGIN: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[\s(\[])(?:last|previous)\s+login(?:\s*[:：>])?\s*$")
        .expect("last login pattern")
});
static USERNAME: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:user\s*name|username|login|logon|account|userid|user\s*id|user|用户名|帐号|账号|登录|登入)(?:\s*[:：>])?\s*$").expect("username pattern")
});
static PASSWORD: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[^A-Za-z0-9])(?:password|passwd|passcode|passphrase|pass\s*phrase|pin|密码|口令)(?:\s*[:：>])?\s*$").expect("password pattern")
});
static CONTINUE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:press|hit)\s+(?:[<\[(]?\s*)?(?:return|enter|any\s+key|space)\b(?:\s*[>\])])?.*(?:continue|get\s+started|start|begin|started)?\.?\s*$").expect("continue pattern")
});
static TERMINAL_REPORT: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"^(?:\x1b\[[?>]?[0-9;]*(?:R|c|n|y|t)|\x1b\][^\x07]*(?:\x07|\x1b\\))+$")
        .expect("terminal report pattern")
});

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Outcome {
    Complete,
    Cancelled,
    Incomplete,
}

#[derive(Default)]
pub struct Actions {
    pub lines: Vec<String>,
    pub outcome: Option<Outcome>,
}

pub struct Login {
    username: String,
    password: Option<String>,
    expiry: Instant,
    tail: String,
    sent_wake: bool,
    sent_username: bool,
    sent_password: bool,
    disabled: bool,
    cancelled: bool,
    expired: bool,
    incomplete: bool,
}

impl Login {
    pub fn new(username: Option<String>, password: Option<String>) -> Self {
        let username = username.unwrap_or_default().trim().to_owned();
        let disabled = username.is_empty() && password.is_none();
        Self {
            username,
            password,
            expiry: Instant::now() + Duration::from_secs(60),
            tail: String::new(),
            sent_wake: false,
            sent_username: false,
            sent_password: false,
            disabled,
            cancelled: false,
            expired: false,
            incomplete: false,
        }
    }

    fn tail_line(&self) -> String {
        ANSI.replace_all(&self.tail, "")
            .rsplit(['\n', '\r'])
            .next()
            .unwrap_or_default()
            .to_owned()
    }

    pub fn user_input(&mut self, data: Option<&str>) -> Option<Outcome> {
        if let Some(data) = data {
            if TERMINAL_REPORT.is_match(data) {
                return None;
            }
            if !data.is_empty()
                && data.bytes().all(|byte| matches!(byte, b'\r' | b'\n'))
                && !self.disabled
                && !self.sent_username
                && !self.sent_password
                && Instant::now() < self.expiry
            {
                let tail = self.tail_line();
                if !username_prompt(&tail) && !PASSWORD.is_match(&tail) {
                    return None;
                }
            }
        }
        self.disabled = true;
        self.expired = false;
        self.password = None;
        if std::mem::replace(&mut self.cancelled, true) {
            None
        } else {
            Some(Outcome::Cancelled)
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        (!self.disabled).then_some(self.expiry)
    }

    pub fn expire(&mut self) -> Option<Outcome> {
        if self.disabled {
            return None;
        }
        self.disabled = true;
        self.expired = true;
        self.password = None;
        let line = self.tail_line();
        if (self.sent_username || self.sent_password)
            && (username_prompt(&line) || PASSWORD.is_match(&line))
        {
            return self.report_incomplete();
        }
        None
    }

    fn report_incomplete(&mut self) -> Option<Outcome> {
        if std::mem::replace(&mut self.incomplete, true) {
            None
        } else {
            Some(Outcome::Incomplete)
        }
    }

    pub fn observe(&mut self, text: &str) -> Actions {
        let mut actions = Actions::default();
        if !self.disabled && Instant::now() >= self.expiry {
            actions.outcome = self.expire();
        }
        if self.disabled && !self.expired {
            return actions;
        }
        self.tail.push_str(text);
        if self.tail.len() > 2048 {
            let mut start = self.tail.len() - 2048;
            while !self.tail.is_char_boundary(start) {
                start += 1;
            }
            self.tail.drain(..start);
        }
        let clean = ANSI.replace_all(&self.tail, "");
        let mut lines = clean.rsplit(['\n', '\r']);
        let line = lines.next().unwrap_or_default();
        let password_prompt = PASSWORD.is_match(line);
        if self.expired {
            if actions.outcome.is_none() && (username_prompt(line) || password_prompt) {
                actions.outcome = self.report_incomplete();
            }
            return actions;
        }
        if (self.sent_username || self.sent_password) && command_prompt(line) {
            self.disabled = true;
            self.password = None;
            actions.outcome = Some(Outcome::Complete);
            return actions;
        }
        if !self.sent_wake && CONTINUE.is_match(line) {
            self.sent_wake = true;
            actions.lines.push("\r".into());
            return actions;
        }
        if !self.sent_username
            && (!self.username.is_empty() || self.password.is_some())
            && (username_prompt(line) || (password_prompt && lines.any(username_prompt)))
        {
            self.sent_username = true;
            actions.lines.push(format!("{}\r", self.username));
        }
        if !self.sent_password
            && password_prompt
            && let Some(password) = self.password.take()
        {
            self.sent_password = true;
            actions.lines.push(format!("{password}\r"));
        } else if !self.sent_password && password_prompt {
            actions.outcome = self.report_incomplete();
        }
        actions
    }
}

fn username_prompt(line: &str) -> bool {
    !LAST_LOGIN.is_match(line) && USERNAME.is_match(line)
}

fn command_prompt(line: &str) -> bool {
    let line = line.trim_end();
    line.chars().count() <= 200
        && line.ends_with(['$', '#', '>'])
        && !LAST_LOGIN.is_match(line)
        && !USERNAME.is_match(line)
        && !PASSWORD.is_match(line)
        && !CONTINUE.is_match(line)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn login_distinguishes_banners_credentials_and_command_prompts() {
        let mut login = Login::new(Some("operator".into()), Some("secret".into()));
        assert!(login.observe("Last login:").lines.is_empty());
        assert_eq!(login.user_input(Some("\r")), None);
        assert_eq!(login.observe("\r\nPress <Enter> to continue").lines, ["\r"]);
        assert_eq!(login.observe("\r\n\x1b[32m用户名：").lines, ["operator\r"]);
        assert_eq!(login.observe("\r\n密码：").lines, ["secret\r"]);
        assert_eq!(
            login.observe("\r\nDevice# ").outcome,
            Some(Outcome::Complete)
        );
    }

    #[test]
    fn manual_input_cancels_credential_submission() {
        let mut login = Login::new(Some("operator".into()), Some("secret".into()));
        assert_eq!(login.user_input(Some("\x1b[1;1R")), None);
        assert_eq!(login.user_input(Some("other")), Some(Outcome::Cancelled));
        assert!(login.observe("\r\nLogin:").lines.is_empty());
    }
}
