use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use uuid::Uuid;

pub const TICKET_TTL_SECS: u64 = 600;
pub const SESSION_TTL_SECS: u64 = 7 * 24 * 3600;
pub const COOKIE_NAME: &str = "mt_personal_session";
pub const LOCAL_HEADER: &str = "x-memtrace-local";

#[derive(Debug)]
struct Inner {
    tickets: HashMap<String, Instant>,
    sessions: HashMap<String, Instant>,
    failed_attempts: u32,
    locked_until: Option<Instant>,
}

#[derive(Clone)]
pub struct SessionStore {
    inner: Arc<Mutex<Inner>>,
}

impl Default for SessionStore {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionStore {
    pub fn new() -> Self {
        Self {
            inner: Arc::new(Mutex::new(Inner {
                tickets: HashMap::new(),
                sessions: HashMap::new(),
                failed_attempts: 0,
                locked_until: None,
            })),
        }
    }

    pub fn mint_ticket(&self) -> String {
        let ticket = format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.tickets.insert(ticket.clone(), Instant::now() + Duration::from_secs(TICKET_TTL_SECS));
        ticket
    }

    pub fn register_custom_ticket(&self, ticket: &str) {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.tickets.insert(ticket.to_string(), Instant::now() + Duration::from_secs(TICKET_TTL_SECS));
    }

    pub fn is_locked(&self) -> bool {
        let g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        g.locked_until.map(|until| Instant::now() < until).unwrap_or(false)
    }

    pub fn exchange_ticket(&self, ticket: &str) -> Result<String, &'static str> {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(until) = g.locked_until {
            if Instant::now() < until {
                return Err("too many failed pairing attempts; try again later");
            }
        }
        let ticket = ticket.trim();
        if ticket.is_empty() {
            g.failed_attempts += 1;
            return Err("missing pairing ticket");
        }
        let expiry = g.tickets.remove(ticket);
        match expiry {
            Some(until) if Instant::now() < until => {
                g.failed_attempts = 0;
                g.locked_until = None;
                let token = format!("mtps_{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple());
                g.sessions.insert(token.clone(), Instant::now() + Duration::from_secs(SESSION_TTL_SECS));
                Ok(token)
            }
            Some(_) => {
                g.failed_attempts += 1;
                if g.failed_attempts >= 10 {
                    g.locked_until = Some(Instant::now() + Duration::from_secs(60));
                }
                Err("pairing ticket expired or already used")
            }
            None => {
                g.failed_attempts += 1;
                if g.failed_attempts >= 10 {
                    g.locked_until = Some(Instant::now() + Duration::from_secs(60));
                }
                Err("invalid pairing ticket")
            }
        }
    }

    pub fn validate_session(&self, token: &str) -> bool {
        let mut g = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        let Some(exp) = g.sessions.get(token).copied() else { return false };
        if Instant::now() >= exp {
            g.sessions.remove(token);
            return false;
        }
        true
    }

    pub fn cookie_for_token(token: &str) -> String {
        format!("{COOKIE_NAME}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={SESSION_TTL_SECS}")
    }

    pub fn extract_session_from_cookie_header(cookie_header: &str) -> Option<String> {
        for part in cookie_header.split(';') {
            let p = part.trim();
            if let Some(val) = p.strip_prefix(&format!("{COOKIE_NAME}=")) {
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
        None
    }
}

pub fn is_host_allowed(host_header: &str, port: u16) -> bool {
    let expected_ip = format!("127.0.0.1:{port}");
    let expected_localhost = format!("localhost:{port}");
    host_header.eq_ignore_ascii_case(&expected_ip) || host_header.eq_ignore_ascii_case(&expected_localhost)
}

pub fn is_origin_allowed(origin: Option<&str>, port: u16) -> bool {
    match origin {
        None => true,
        Some("") => true,
        Some(o) => {
            let allowed = [
                format!("http://127.0.0.1:{port}"),
                format!("http://localhost:{port}"),
            ];
            allowed.iter().any(|a| o.eq_ignore_ascii_case(a))
        }
    }
}

pub fn open_url_in_browser(url: &str) {
    #[cfg(target_os = "windows")]
    {
        let _ = std::process::Command::new("cmd")
            .args(["/c", "start", "", url])
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(target_os = "macos")]
    {
        let _ = std::process::Command::new("open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let _ = std::process::Command::new("xdg-open")
            .arg(url)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn();
    }
}
