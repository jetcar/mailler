//! Production inbound SMTP listener preserving the .NET Mailler behavior.
use base64::{Engine as _, engine::general_purpose::STANDARD};
use chrono::{DateTime, Duration as ChronoDuration, NaiveDateTime, Utc};
use mailparse::{MailAddr, MailHeaderMap, ParsedMail};
use serde_json::{Map, Value, json};
use std::{
    io,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
    sync::Arc,
    task::{Context, Poll},
    time::Duration,
};
use subtle::ConstantTimeEq;
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, ReadBuf},
    net::{TcpListener, TcpStream},
};
use tokio_rustls::{
    TlsAcceptor,
    rustls::{
        self,
        pki_types::{CertificateDer, PrivateKeyDer, PrivatePkcs8KeyDer},
    },
};

const MAX_MESSAGE_BYTES: usize = 25 * 1024 * 1024;
const MAX_LINE_BYTES: usize = 1_048_576;
const MAX_RAW_HEADERS: usize = 128;
const MAX_RAW_HEADERS_BYTES: usize = 64 * 1024;
const MAX_PROXY_V2_PAYLOAD: usize = 4096;
const PROXY_V2_SIG: [u8; 12] = *b"\r\n\r\n\x00\r\nQUIT\n";

pub(crate) struct ReceiveConfig {
    ports: Vec<u16>,
    tls: Option<TlsAcceptor>,
    hostname: String,
    auth_ports: Vec<u16>,
    username: Option<String>,
    password: Option<String>,
    require_starttls: bool,
    local_domains: Vec<String>,
}

#[derive(Clone, Copy)]
struct PeerInfo {
    client_ip: IpAddr,
    proxy_ip: Option<IpAddr>,
}

struct Envelope<'a> {
    peer: PeerInfo,
    port: u16,
    helo: Option<&'a str>,
    mail_from: Option<&'a str>,
    recipients: &'a [String],
    secure: bool,
    authenticated: bool,
}

struct PrefixedStream<S> {
    prefix: Vec<u8>,
    pos: usize,
    inner: S,
}

impl<S> PrefixedStream<S> {
    fn new(inner: S, prefix: Vec<u8>) -> Self {
        Self {
            prefix,
            pos: 0,
            inner,
        }
    }
}

impl<S: AsyncRead + Unpin> AsyncRead for PrefixedStream<S> {
    fn poll_read(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &mut ReadBuf<'_>,
    ) -> Poll<io::Result<()>> {
        let this = self.get_mut();
        if this.pos < this.prefix.len() {
            let remaining = &this.prefix[this.pos..];
            let count = remaining.len().min(buf.remaining());
            buf.put_slice(&remaining[..count]);
            this.pos += count;
            if this.pos >= this.prefix.len() {
                this.prefix.clear();
                this.pos = 0;
            }
            return Poll::Ready(Ok(()));
        }
        Pin::new(&mut this.inner).poll_read(cx, buf)
    }
}

impl<S: AsyncWrite + Unpin> AsyncWrite for PrefixedStream<S> {
    fn poll_write(
        self: Pin<&mut Self>,
        cx: &mut Context<'_>,
        buf: &[u8],
    ) -> Poll<io::Result<usize>> {
        Pin::new(&mut self.get_mut().inner).poll_write(cx, buf)
    }

    fn poll_flush(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_flush(cx)
    }

    fn poll_shutdown(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        Pin::new(&mut self.get_mut().inner).poll_shutdown(cx)
    }
}

fn is_trusted_proxy(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => v4.is_loopback() || v4.is_private() || v4.is_link_local(),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return mapped.is_loopback() || mapped.is_private() || mapped.is_link_local();
            }
            let seg0 = v6.segments()[0];
            v6.is_loopback() || (seg0 & 0xfe00) == 0xfc00 || (seg0 & 0xffc0) == 0xfe80
        }
    }
}

fn parse_proxy_v2_header(data: &[u8], peer: IpAddr) -> Result<(IpAddr, Option<IpAddr>), ()> {
    if data.len() < 16 || data[..12] != PROXY_V2_SIG {
        return Err(());
    }
    let ver_cmd = data[12];
    if (ver_cmd >> 4) != 2 {
        return Err(());
    }
    let fam_proto = data[13];
    let payload_len = u16::from_be_bytes([data[14], data[15]]) as usize;
    if payload_len > MAX_PROXY_V2_PAYLOAD || data.len() < 16 + payload_len {
        return Err(());
    }
    let payload = &data[16..16 + payload_len];
    match ver_cmd & 0x0F {
        0x00 => Ok((peer, Some(peer))),
        0x01 => match fam_proto & 0xF0 {
            0x10 if payload.len() >= 12 => {
                let src = Ipv4Addr::new(payload[0], payload[1], payload[2], payload[3]);
                Ok((IpAddr::V4(src), Some(peer)))
            }
            0x20 if payload.len() >= 36 => {
                let octets: [u8; 16] = payload[..16].try_into().map_err(|_| ())?;
                Ok((IpAddr::V6(Ipv6Addr::from(octets)), Some(peer)))
            }
            _ => Ok((peer, Some(peer))),
        },
        _ => Err(()),
    }
}

async fn read_proxy_v2(
    stream: &mut TcpStream,
    peer: SocketAddr,
) -> Result<(PeerInfo, Vec<u8>), ()> {
    if !is_trusted_proxy(peer.ip()) {
        return Ok((
            PeerInfo {
                client_ip: peer.ip(),
                proxy_ip: None,
            },
            Vec::new(),
        ));
    }
    let mut header = Vec::with_capacity(16);
    while header.len() < PROXY_V2_SIG.len() {
        let mut byte = [0u8; 1];
        match tokio::time::timeout(Duration::from_millis(150), stream.read(&mut byte)).await {
            Ok(Ok(0)) => {
                if header.is_empty() {
                    return Err(());
                }
                return Ok((
                    PeerInfo {
                        client_ip: peer.ip(),
                        proxy_ip: None,
                    },
                    header,
                ));
            }
            Ok(Ok(_)) => {
                let index = header.len();
                header.push(byte[0]);
                if byte[0] != PROXY_V2_SIG[index] {
                    return Ok((
                        PeerInfo {
                            client_ip: peer.ip(),
                            proxy_ip: None,
                        },
                        header,
                    ));
                }
            }
            Ok(Err(_)) => return Err(()),
            Err(_) => {
                return Ok((
                    PeerInfo {
                        client_ip: peer.ip(),
                        proxy_ip: None,
                    },
                    header,
                ));
            }
        }
    }
    let mut tail = [0u8; 4];
    tokio::time::timeout(Duration::from_secs(1), stream.read_exact(&mut tail))
        .await
        .map_err(|_| ())?
        .map_err(|_| ())?;
    let payload_len = u16::from_be_bytes([tail[2], tail[3]]) as usize;
    if payload_len > MAX_PROXY_V2_PAYLOAD {
        return Err(());
    }
    let mut full = Vec::with_capacity(16 + payload_len);
    full.extend_from_slice(&header);
    full.extend_from_slice(&tail);
    if payload_len > 0 {
        let mut payload = vec![0u8; payload_len];
        tokio::time::timeout(Duration::from_secs(1), stream.read_exact(&mut payload))
            .await
            .map_err(|_| ())?
            .map_err(|_| ())?;
        full.extend_from_slice(&payload);
    }
    let (client_ip, proxy_ip) = parse_proxy_v2_header(&full, peer.ip())?;
    Ok((
        PeerInfo {
            client_ip,
            proxy_ip,
        },
        Vec::new(),
    ))
}

fn read_artifact(path: &str, maximum: u64) -> Result<Vec<u8>, &'static str> {
    let path = std::path::Path::new(path);
    if !path.is_absolute() {
        return Err("Mail SMTP receive artifact must be absolute");
    }
    let metadata = std::fs::metadata(path).map_err(|_| "Missing Mail SMTP receive artifact")?;
    if !metadata.is_file() || metadata.len() > maximum {
        return Err("Invalid Mail SMTP receive artifact");
    }
    std::fs::read(path).map_err(|_| "Cannot read Mail SMTP receive artifact")
}

impl ReceiveConfig {
    pub(crate) fn from_config(config: &Value) -> Result<Option<Self>, &'static str> {
        let Some(receive) = config.get("smtpReceive") else {
            return Ok(None);
        };
        let ports = match receive.get("ports") {
            None | Some(Value::Null) => vec![25, 587, 465],
            Some(value) => {
                let values = value.as_array().ok_or("Invalid Mail SMTP receive ports")?;
                let mut ports = Vec::new();
                for value in values {
                    let port = value
                        .as_u64()
                        .and_then(|value| u16::try_from(value).ok())
                        .filter(|port| *port > 0)
                        .ok_or("Invalid Mail SMTP receive port")?;
                    if !ports.contains(&port) {
                        ports.push(port);
                    }
                }
                if ports.is_empty() {
                    return Err("Mail SMTP receive ports are empty");
                }
                ports
            }
        };
        let hostname = receive
            .get("hostname")
            .and_then(Value::as_str)
            .unwrap_or("mailler")
            .trim()
            .to_owned();
        if hostname.is_empty()
            || hostname
                .chars()
                .any(|c| c.is_control() || c.is_whitespace())
        {
            return Err("Invalid Mail SMTP hostname");
        }
        let local_domains = match receive.get("localDomains") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => {
                let values = value.as_array().ok_or("Invalid Mail SMTP local domains")?;
                let mut domains = Vec::new();
                for value in values {
                    let domain = value
                        .as_str()
                        .map(|item| item.trim().to_ascii_lowercase())
                        .filter(|item| {
                            !item.is_empty()
                                && !item.chars().any(|c| c.is_control() || c.is_whitespace())
                        })
                        .ok_or("Invalid Mail SMTP local domain")?;
                    if !domains.contains(&domain) {
                        domains.push(domain);
                    }
                }
                domains
            }
        };
        let auth_ports = match receive.get("authPorts") {
            None | Some(Value::Null) => Vec::new(),
            Some(value) => {
                let values = value.as_array().ok_or("Invalid Mail SMTP auth ports")?;
                let mut auth_ports = Vec::new();
                for value in values {
                    let port = value
                        .as_u64()
                        .and_then(|value| u16::try_from(value).ok())
                        .filter(|port| *port > 0)
                        .ok_or("Invalid Mail SMTP auth port")?;
                    if !auth_ports.contains(&port) {
                        auth_ports.push(port);
                    }
                }
                auth_ports
            }
        };
        if auth_ports.iter().any(|port| !ports.contains(port)) {
            return Err("Mail SMTP auth port is not a receive port");
        }
        let username = receive
            .get("username")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        let password = receive
            .get("password")
            .and_then(Value::as_str)
            .filter(|value| !value.is_empty())
            .map(str::to_owned);
        if auth_ports.is_empty() && (username.is_some() || password.is_some()) {
            return Err("Mail SMTP auth ports are required with credentials");
        }
        if !auth_ports.is_empty() && (username.is_none() || password.is_none()) {
            return Err("Mail SMTP auth credentials are required");
        }
        let require_starttls = receive
            .get("requireStartTls")
            .and_then(Value::as_bool)
            .unwrap_or(true);
        let certificate = receive.get("certDerPath").and_then(Value::as_str);
        let private_key = receive.get("keyDerPath").and_then(Value::as_str);
        let tls = match (certificate, private_key) {
            (None, None) => None,
            (Some(certificate), Some(private_key)) => {
                let certificate = read_artifact(certificate, 32768)?;
                let private_key = read_artifact(private_key, 16384)?;
                let config = rustls::ServerConfig::builder_with_provider(Arc::new(
                    rustls::crypto::ring::default_provider(),
                ))
                .with_safe_default_protocol_versions()
                .map_err(|_| "Invalid Mail SMTP TLS")?
                .with_no_client_auth()
                .with_single_cert(
                    vec![CertificateDer::from(certificate)],
                    PrivateKeyDer::Pkcs8(PrivatePkcs8KeyDer::from(private_key)),
                )
                .map_err(|_| "Invalid Mail SMTP TLS")?;
                Some(TlsAcceptor::from(Arc::new(config)))
            }
            _ => return Err("Mail SMTP TLS certificate and key must be supplied together"),
        };
        if ports.contains(&465) && tls.is_none() {
            return Err("Mail SMTP port 465 requires TLS material");
        }
        if tls.is_none() && auth_ports.iter().any(|port| *port != 465) {
            return Err("Mail SMTP auth requires TLS material");
        }
        Ok(Some(Self {
            ports,
            tls,
            hostname,
            auth_ports,
            username,
            password,
            require_starttls,
            local_domains,
        }))
    }
}

pub(crate) async fn start(postgres_url: String, config: ReceiveConfig) -> Result<(), &'static str> {
    let config = Arc::new(config);
    for &port in &config.ports {
        let listener = TcpListener::bind(("0.0.0.0", port))
            .await
            .map_err(|_| "Cannot bind Mail SMTP listener")?;
        let config = Arc::clone(&config);
        let postgres_url = postgres_url.clone();
        tokio::spawn(async move {
            loop {
                match listener.accept().await {
                    Ok((socket, peer)) => {
                        let config = Arc::clone(&config);
                        let postgres_url = postgres_url.clone();
                        tokio::spawn(async move {
                            handle(socket, peer, port, config, postgres_url).await;
                        });
                    }
                    Err(_) => tokio::time::sleep(Duration::from_millis(100)).await,
                }
            }
        });
    }
    Ok(())
}

async fn handle(
    mut socket: TcpStream,
    peer_addr: SocketAddr,
    port: u16,
    config: Arc<ReceiveConfig>,
    postgres_url: String,
) {
    let Ok((peer, leftover)) = read_proxy_v2(&mut socket, peer_addr).await else {
        return;
    };
    let mut stream = PrefixedStream::new(socket, leftover);
    if port == 465 {
        let Some(acceptor) = config.tls.as_ref() else {
            return;
        };
        if let Ok(mut tls) = acceptor.accept(stream).await {
            session(
                &mut tls,
                peer,
                port,
                &config,
                &postgres_url,
                true,
                true,
                None,
                None,
            )
            .await;
        }
    } else if config.tls.is_some() {
        starttls_session(stream, peer, port, config, postgres_url).await;
    } else {
        session(
            &mut stream,
            peer,
            port,
            &config,
            &postgres_url,
            true,
            false,
            None,
            None,
        )
        .await;
    }
}

async fn starttls_session<S: AsyncRead + AsyncWrite + Unpin>(
    mut socket: S,
    peer: PeerInfo,
    port: u16,
    config: Arc<ReceiveConfig>,
    postgres_url: String,
) {
    if !write_line(&mut socket, "220 Mailler SMTP Server").await {
        return;
    }
    let mut helo = None;
    loop {
        let Some(line) = read_line(&mut socket).await else {
            return;
        };
        let command = line.trim();
        if let Some(value) =
            command_value(command, "EHLO").or_else(|| command_value(command, "HELO"))
        {
            let value = value.trim();
            if !value.is_empty() {
                helo = Some(value.to_owned());
            }
            let _ = write_line(&mut socket, &format!("250-{}", config.hostname)).await;
            let _ = write_line(&mut socket, "250-STARTTLS").await;
            let _ = write_line(&mut socket, "250 OK").await;
        } else if command.eq_ignore_ascii_case("STARTTLS") {
            let _ = write_line(&mut socket, "220 Ready to start TLS").await;
            let Some(acceptor) = config.tls.as_ref() else {
                return;
            };
            if let Ok(mut tls) = acceptor.accept(socket).await {
                session(
                    &mut tls,
                    peer,
                    port,
                    &config,
                    &postgres_url,
                    false,
                    true,
                    None,
                    helo,
                )
                .await;
            }
            return;
        } else if command.eq_ignore_ascii_case("QUIT") {
            let _ = write_line(&mut socket, "221 Bye").await;
            return;
        } else if command.eq_ignore_ascii_case("NOOP") {
            let _ = write_line(&mut socket, "250 OK").await;
        } else if command_value(command, "MAIL FROM:").is_some()
            || command_value(command, "RCPT TO:").is_some()
            || command_value(command, "AUTH ").is_some()
            || command.eq_ignore_ascii_case("DATA")
            || command.eq_ignore_ascii_case("RSET")
        {
            session(
                &mut socket,
                peer,
                port,
                &config,
                &postgres_url,
                false,
                false,
                Some(line),
                helo,
            )
            .await;
            return;
        } else {
            let _ = write_line(&mut socket, "530 Must issue STARTTLS first").await;
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn session<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    peer: PeerInfo,
    port: u16,
    config: &ReceiveConfig,
    postgres_url: &str,
    greet: bool,
    secure: bool,
    first_line: Option<String>,
    initial_helo: Option<String>,
) {
    if greet && !write_line(stream, "220 Mailler SMTP Server").await {
        return;
    }
    let require_auth = config.auth_ports.contains(&port);
    let mut authenticated = false;
    let mut helo = initial_helo;
    let mut mail_from: Option<String> = None;
    let mut recipients = Vec::new();
    let mut reading_data = false;
    let mut message = Vec::new();
    let mut total = 0usize;
    let mut pending = first_line;
    loop {
        let line = if let Some(line) = pending.take() {
            line
        } else {
            let Some(line) = read_line(stream).await else {
                return;
            };
            line
        };
        if reading_data {
            if line == "." {
                reading_data = false;
                let envelope = Envelope {
                    peer,
                    port,
                    helo: helo.as_deref(),
                    mail_from: mail_from.as_deref(),
                    recipients: &recipients,
                    secure,
                    authenticated,
                };
                handle_data(stream, postgres_url, config, &envelope, &message).await;
                mail_from = None;
                recipients.clear();
                message.clear();
                total = 0;
                continue;
            }
            let data = if let Some(stripped) = line.strip_prefix("..") {
                format!(".{stripped}")
            } else {
                line
            };
            total = total.saturating_add(data.len() + 2);
            if total > MAX_MESSAGE_BYTES {
                reading_data = false;
                mail_from = None;
                recipients.clear();
                message.clear();
                let _ = write_line(stream, "552 Message size exceeds fixed maximum").await;
                continue;
            }
            message.push(data);
            continue;
        }
        let command = line.trim();
        if let Some(value) =
            command_value(command, "EHLO").or_else(|| command_value(command, "HELO"))
        {
            let value = value.trim();
            if !value.is_empty() {
                helo = Some(value.to_owned());
            }
            let _ = write_line(stream, &format!("250-{}", config.hostname)).await;
            if config.tls.is_some() && port != 465 && !secure {
                let _ = write_line(stream, "250-STARTTLS").await;
            }
            if require_auth && secure {
                let _ = write_line(stream, "250-AUTH PLAIN LOGIN").await;
            }
            let _ = write_line(stream, "250 OK").await;
        } else if command_value(command, "AUTH ").is_some() {
            if !require_auth {
                let _ = write_line(stream, "503 Authentication not enabled").await;
            } else if config.require_starttls && !secure {
                let _ = write_line(stream, "538 Encryption required for authentication").await;
            } else {
                handle_auth(stream, command, config, &mut authenticated).await;
            }
        } else if let Some(value) = command_value(command, "MAIL FROM:") {
            if require_auth && config.require_starttls && !secure {
                let _ = write_line(stream, "530 Must issue STARTTLS first").await;
            } else if require_auth && !authenticated {
                let _ = write_line(stream, "530 Authentication required").await;
            } else {
                mail_from = extract_mail_from(value);
                recipients.clear();
                let _ = write_line(stream, "250 OK").await;
            }
        } else if let Some(value) = command_value(command, "RCPT TO:") {
            if let Some(recipient) = extract_address(value) {
                recipients.push(recipient);
            }
            let _ = write_line(stream, "250 OK").await;
        } else if command.eq_ignore_ascii_case("DATA") {
            if recipients.is_empty() {
                let _ = write_line(stream, "554 No valid recipients").await;
            } else {
                reading_data = true;
                message.clear();
                total = 0;
                let _ = write_line(stream, "354 End data with <CR><LF>.<CR><LF>").await;
            }
        } else if command.eq_ignore_ascii_case("RSET") {
            mail_from = None;
            recipients.clear();
            message.clear();
            reading_data = false;
            let _ = write_line(stream, "250 OK").await;
        } else if command.eq_ignore_ascii_case("NOOP") {
            let _ = write_line(stream, "250 OK").await;
        } else if command.eq_ignore_ascii_case("QUIT") {
            let _ = write_line(stream, "221 Bye").await;
            return;
        } else if command.eq_ignore_ascii_case("STARTTLS") {
            let _ = write_line(stream, "454 TLS not available").await;
        } else {
            let _ = write_line(stream, "250 OK").await;
        }
    }
}

async fn handle_data<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    postgres_url: &str,
    config: &ReceiveConfig,
    envelope: &Envelope<'_>,
    message: &[String],
) {
    if envelope.recipients.is_empty() || message.is_empty() {
        let _ = write_line(stream, "250 Message accepted for delivery").await;
        return;
    }
    let raw = message.join("\r\n");
    let Ok(parsed) = parse_message(raw.as_bytes()) else {
        let _ = write_line(stream, "451 Requested action aborted").await;
        return;
    };
    let proxy_str = envelope
        .peer
        .proxy_ip
        .map_or_else(|| "none".to_owned(), |ip| ip.to_string());
    let helo_log = sanitize_log(envelope.helo.unwrap_or(""), 120);
    let mail_from_log = sanitize_log(envelope.mail_from.unwrap_or(""), 160);
    let from_log = sanitize_log(&parsed.from, 160);
    let rcpt_log = sanitize_log(&envelope.recipients.join(","), 200);

    if let Err(rejection) = check_spoofing(
        envelope.authenticated,
        &config.local_domains,
        envelope.mail_from,
        envelope.recipients,
        &parsed,
    ) {
        eprintln!(
            "mailler-smtp REJECTED client_ip={} proxy_ip={} port={} helo={:?} mail_from={:?} from={:?} rcpt_to={:?} reason={:?}",
            envelope.peer.client_ip,
            proxy_str,
            envelope.port,
            helo_log,
            mail_from_log,
            from_log,
            rcpt_log,
            rejection
        );
        let _ = write_line(stream, rejection).await;
        return;
    }

    match persist(postgres_url, envelope, &parsed).await {
        Ok(stored) => {
            let mid_log = sanitize_log(parsed.message_id.as_deref().unwrap_or(""), 160);
            eprintln!(
                "mailler-smtp ACCEPTED client_ip={} proxy_ip={} port={} helo={:?} mail_from={:?} from={:?} rcpt_to={:?} stored={} message_id={:?}",
                envelope.peer.client_ip,
                proxy_str,
                envelope.port,
                helo_log,
                mail_from_log,
                from_log,
                rcpt_log,
                stored,
                mid_log
            );
            let _ = write_line(stream, "250 Message accepted for delivery").await;
        }
        Err(()) => {
            eprintln!(
                "mailler-smtp ERROR client_ip={} proxy_ip={} port={} mail_from={:?} rcpt_to={:?} reason=\"persist_failed\"",
                envelope.peer.client_ip, proxy_str, envelope.port, mail_from_log, rcpt_log
            );
            let _ = write_line(stream, "451 Requested action aborted").await;
        }
    }
}

async fn handle_auth<S: AsyncRead + AsyncWrite + Unpin>(
    stream: &mut S,
    command: &str,
    config: &ReceiveConfig,
    authenticated: &mut bool,
) {
    let Some(expected_user) = config.username.as_deref() else {
        let _ = write_line(stream, "535 Authentication failed").await;
        return;
    };
    let Some(expected_password) = config.password.as_deref() else {
        let _ = write_line(stream, "535 Authentication failed").await;
        return;
    };
    let rest = command_value(command, "AUTH ").unwrap_or("").trim();
    let credentials = if let Some(token) = command_value(rest, "PLAIN ") {
        STANDARD
            .decode(token.trim())
            .ok()
            .and_then(|bytes| String::from_utf8(bytes).ok())
            .and_then(|decoded| {
                let mut parts = decoded.split('\0');
                let _ = parts.next()?;
                Some((parts.next()?.to_owned(), parts.next()?.to_owned()))
            })
    } else if rest.eq_ignore_ascii_case("LOGIN") {
        if !write_line(stream, "334 VXNlcm5hbWU6").await {
            return;
        }
        let user = read_line(stream)
            .await
            .and_then(|value| STANDARD.decode(value.trim()).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok());
        if !write_line(stream, "334 UGFzc3dvcmQ6").await {
            return;
        }
        let password = read_line(stream)
            .await
            .and_then(|value| STANDARD.decode(value.trim()).ok())
            .and_then(|bytes| String::from_utf8(bytes).ok());
        user.zip(password)
    } else {
        None
    };
    let valid = credentials.is_some_and(|(user, password)| {
        bool::from(user.as_bytes().ct_eq(expected_user.as_bytes()))
            & bool::from(password.as_bytes().ct_eq(expected_password.as_bytes()))
    });
    if valid {
        *authenticated = true;
        let _ = write_line(stream, "235 2.7.0 Authentication successful").await;
    } else {
        let _ = write_line(stream, "535 5.7.8 Authentication failed").await;
    }
}

fn command_value<'a>(command: &'a str, prefix: &str) -> Option<&'a str> {
    command
        .get(..prefix.len())
        .filter(|head| head.eq_ignore_ascii_case(prefix))
        .map(|_| &command[prefix.len()..])
}

fn strip_smtp_params(input: &str) -> &str {
    let trimmed = input.trim();
    if let Some(rest) = trimmed.strip_prefix('<') {
        if let Some(end) = rest.find('>') {
            return rest[..end].trim();
        }
        return rest.trim();
    }
    trimmed.split_whitespace().next().unwrap_or("")
}

fn extract_address(input: &str) -> Option<String> {
    let addr = strip_smtp_params(input);
    (!addr.is_empty()).then(|| addr.to_owned())
}

fn extract_mail_from(input: &str) -> Option<String> {
    let trimmed = input.trim();
    if trimmed.starts_with("<>") {
        return Some(String::new());
    }
    Some(strip_smtp_params(trimmed).to_owned())
}

fn sanitize_log(value: &str, max_len: usize) -> String {
    let mut out = String::new();
    for ch in value.chars() {
        let clean = if ch.is_control() { ' ' } else { ch };
        if out.len() + clean.len_utf8() > max_len {
            break;
        }
        out.push(clean);
    }
    out
}

fn extract_domain(addr: &str) -> Option<String> {
    let cleaned = addr
        .trim()
        .trim_start_matches('<')
        .trim_end_matches('>')
        .trim();
    let (_, domain) = cleaned.rsplit_once('@')?;
    let domain = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    (!domain.is_empty()).then_some(domain)
}

fn domain_matches_local(domain: &str, local_domains: &[String]) -> bool {
    let normalized = domain.trim().trim_end_matches('.').to_ascii_lowercase();
    local_domains
        .iter()
        .any(|local| normalized == *local || normalized.ends_with(&format!(".{local}")))
}

fn extract_from_addresses(from_header: &str) -> Vec<String> {
    let mut out = Vec::new();
    if let Ok(parsed) = mailparse::addrparse(from_header) {
        for item in parsed.iter() {
            match item {
                MailAddr::Single(info) => {
                    let addr = info.addr.trim().to_ascii_lowercase();
                    if !addr.is_empty() {
                        out.push(addr);
                    }
                }
                MailAddr::Group(group) => {
                    for info in &group.addrs {
                        let addr = info.addr.trim().to_ascii_lowercase();
                        if !addr.is_empty() {
                            out.push(addr);
                        }
                    }
                }
            }
        }
    }
    if out.is_empty() {
        let fallback = strip_smtp_params(from_header).to_ascii_lowercase();
        if !fallback.is_empty() {
            out.push(fallback);
        }
    }
    out
}

fn check_spoofing(
    authenticated: bool,
    local_domains: &[String],
    mail_from: Option<&str>,
    recipients: &[String],
    parsed: &Parsed,
) -> Result<(), &'static str> {
    if authenticated {
        return Ok(());
    }
    let from_addrs = extract_from_addresses(&parsed.from);
    let envelope_from = mail_from
        .map(|v| v.trim().to_ascii_lowercase())
        .filter(|v| !v.is_empty());

    // Self-spoof check: unauthenticated sender claiming to be one of the recipients.
    for recipient in recipients {
        let rcpt = recipient.trim().to_ascii_lowercase();
        if rcpt.is_empty() {
            continue;
        }
        if envelope_from.as_deref() == Some(rcpt.as_str()) || from_addrs.contains(&rcpt) {
            return Err("550 5.7.1 Spoofed sender address rejected");
        }
    }

    // Local-domain spoof check: unauthenticated external mail claiming owned domains.
    if !local_domains.is_empty() {
        if let Some(ref mf) = envelope_from
            && extract_domain(mf)
                .as_deref()
                .is_some_and(|dom| domain_matches_local(dom, local_domains))
        {
            return Err("550 5.7.1 Unauthenticated mail from local domain rejected");
        }
        if from_addrs.iter().any(|addr| {
            extract_domain(addr)
                .as_deref()
                .is_some_and(|dom| domain_matches_local(dom, local_domains))
        }) {
            return Err("550 5.7.1 Unauthenticated mail from local domain rejected");
        }
        if let Some(ref mid) = parsed.message_id
            && extract_domain(mid)
                .as_deref()
                .is_some_and(|dom| domain_matches_local(dom, local_domains))
        {
            return Err("550 5.7.1 Forged local Message-Id rejected");
        }
    }
    Ok(())
}

async fn read_line<S: AsyncRead + Unpin>(stream: &mut S) -> Option<String> {
    let mut bytes = Vec::new();
    loop {
        let byte = stream.read_u8().await.ok()?;
        if byte == b'\n' {
            break;
        }
        bytes.push(byte);
        if bytes.len() > MAX_LINE_BYTES {
            return None;
        }
    }
    if bytes.last() == Some(&b'\r') {
        bytes.pop();
    }
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

async fn write_line<S: AsyncWrite + Unpin>(stream: &mut S, line: &str) -> bool {
    stream.write_all(line.as_bytes()).await.is_ok() && stream.write_all(b"\r\n").await.is_ok()
}

struct Parsed {
    message_id: Option<String>,
    from: String,
    to: String,
    cc: String,
    subject: String,
    received: NaiveDateTime,
    text: String,
    html: String,
    raw_headers: Map<String, Value>,
}

fn parse_message(raw: &[u8]) -> Result<Parsed, ()> {
    parse_message_at(raw, Utc::now().naive_utc())
}

fn parse_message_at(raw: &[u8], now: NaiveDateTime) -> Result<Parsed, ()> {
    let parsed = mailparse::parse_mail(raw).map_err(|_| ())?;
    let header = |name: &str| {
        parsed
            .headers
            .get_first_value(name)
            .filter(|value| !value.is_empty())
    };
    let mut raw_headers = Map::new();
    let mut header_bytes = 0usize;
    for (header_count, h) in parsed.headers.iter().enumerate() {
        if header_count >= MAX_RAW_HEADERS {
            break;
        }
        let key = h.get_key();
        let val = h.get_value();
        let entry_bytes = key.len() + val.len();
        if header_bytes.saturating_add(entry_bytes) > MAX_RAW_HEADERS_BYTES {
            break;
        }
        header_bytes += entry_bytes;
        match raw_headers.get_mut(&key) {
            Some(Value::Array(items)) => items.push(Value::String(val)),
            Some(existing) => {
                let first = existing.take();
                *existing = Value::Array(vec![first, Value::String(val)]);
            }
            None => {
                raw_headers.insert(key, Value::String(val));
            }
        }
    }
    let max_future = now + ChronoDuration::minutes(5);
    let received = header("Date")
        .and_then(|value| mailparse::dateparse(&value).ok())
        .and_then(|timestamp| DateTime::<Utc>::from_timestamp(timestamp, 0))
        .map(|value| value.naive_utc())
        .map(|dt| if dt > max_future { now } else { dt })
        .unwrap_or(now);
    let (mut text, mut html) = (None, None);
    collect_bodies(&parsed, &mut text, &mut html);
    Ok(Parsed {
        message_id: header("Message-Id"),
        from: header("From").unwrap_or_default(),
        to: header("To").unwrap_or_default(),
        cc: header("Cc").unwrap_or_default(),
        subject: header("Subject").unwrap_or_else(|| "(no subject)".into()),
        received,
        text: text.unwrap_or_default(),
        html: html.unwrap_or_default(),
        raw_headers,
    })
}

fn collect_bodies(mail: &ParsedMail, text: &mut Option<String>, html: &mut Option<String>) {
    let attachment = mail
        .headers
        .get_first_value("Content-Disposition")
        .is_some_and(|value| value.to_ascii_lowercase().starts_with("attachment"));
    if !attachment {
        if mail.ctype.mimetype == "text/plain" && text.is_none() {
            *text = mail.get_body().ok();
        } else if mail.ctype.mimetype == "text/html" && html.is_none() {
            *html = mail.get_body().ok();
        }
    }
    for part in &mail.subparts {
        collect_bodies(part, text, html);
    }
}

async fn persist(
    postgres_url: &str,
    envelope: &Envelope<'_>,
    parsed: &Parsed,
) -> Result<usize, ()> {
    if envelope.recipients.is_empty() {
        return Ok(0);
    }
    let created = Utc::now().naive_utc();
    let metadata = json!({
        "envelope": {
            "client_ip": envelope.peer.client_ip.to_string(),
            "proxy_ip": envelope.peer.proxy_ip.map(|ip| ip.to_string()),
            "port": envelope.port,
            "helo": envelope.helo,
            "mail_from": envelope.mail_from,
            "rcpt_to": envelope.recipients,
            "tls": envelope.secure,
            "authenticated": envelope.authenticated,
            "received_at": Utc::now().to_rfc3339(),
        },
        "headers": parsed.raw_headers,
    });
    let raw_headers_json = metadata.to_string();
    let (client, connection) = tokio_postgres::connect(postgres_url, tokio_postgres::NoTls)
        .await
        .map_err(|_| ())?;
    tokio::spawn(async move {
        let _ = connection.await;
    });
    let mut stored = 0usize;
    for recipient in envelope.recipients {
        let Some(row) = client
            .query_opt(
                "SELECT id FROM email_accounts WHERE email_address=$1",
                &[recipient],
            )
            .await
            .map_err(|_| ())?
        else {
            continue;
        };
        let account: i32 = row.get(0);
        client
            .execute(
                "INSERT INTO messages(account_id,message_id,from_address,to_addresses,cc_addresses,subject,body_text,body_html,received_date,folder,is_read,is_starred,created_at,raw_headers) VALUES($1,$2,$3,$4,$5,$6,$7,$8,$9,'INBOX',false,false,$10,$11::text::jsonb)",
                &[
                    &account,
                    &parsed.message_id,
                    &parsed.from,
                    &parsed.to,
                    &parsed.cc,
                    &parsed.subject,
                    &parsed.text,
                    &parsed.html,
                    &parsed.received,
                    &created,
                    &raw_headers_json,
                ],
            )
            .await
            .map_err(|_| ())?;
        stored += 1;
    }
    Ok(stored)
}

#[cfg(test)]
mod tests {
    use super::{
        PROXY_V2_SIG, PrefixedStream, ReceiveConfig, check_spoofing, parse_message,
        parse_message_at, parse_proxy_v2_header,
    };
    use chrono::DateTime;
    use serde_json::{Value, json};
    use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
    use tokio::io::AsyncReadExt;

    #[test]
    fn receive_config_is_explicit() {
        let plain = json!({"smtpReceive":{"ports":[2525],"hostname":"mailler"}});
        let config = ReceiveConfig::from_config(&plain).unwrap().unwrap();
        assert_eq!(config.ports, vec![2525]);
        assert!(config.tls.is_none());
        assert!(config.local_domains.is_empty());

        let with_domains = json!({"smtpReceive":{"ports":[2525],"hostname":"mailler","localDomains":["Passi.Cloud","passi.cloud"]}});
        let config = ReceiveConfig::from_config(&with_domains).unwrap().unwrap();
        assert_eq!(config.local_domains, vec!["passi.cloud".to_owned()]);

        assert!(ReceiveConfig::from_config(&json!({})).unwrap().is_none());
        for invalid in [
            json!({"smtpReceive":{"ports":[]}}),
            json!({"smtpReceive":{"ports":[0]}}),
            json!({"smtpReceive":{"ports":[465]}}),
            json!({"smtpReceive":{"ports":[2525],"hostname":"bad name"}}),
            json!({"smtpReceive":{"ports":[2525],"localDomains":[""]}}),
            json!({"smtpReceive":{"ports":[2525],"localDomains":["bad domain"]}}),
            json!({"smtpReceive":{"ports":[2525],"certDerPath":"/x"}}),
            json!({"smtpReceive":{"ports":[2525],"authPorts":[2525]}}),
            json!({"smtpReceive":{"ports":[2525],"username":"u","password":"p"}}),
            json!({"smtpReceive":{"ports":[2525],"authPorts":[2587],"username":"u","password":"p"}}),
            json!({"smtpReceive":{"ports":[2525],"authPorts":[2525],"username":"u","password":"p"}}),
        ] {
            assert!(ReceiveConfig::from_config(&invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn parses_mime_headers_and_alternative_bodies() {
        let raw = b"Received: from a.example\r\nReceived: from b.example\r\nFrom: Sender <sender@example.test>\r\nTo: Inbox <inbox@example.test>\r\nCc: Copy <copy@example.test>\r\nSubject: =?utf-8?B?SGVsbG8gSW5ib3VuZA==?=\r\nMessage-Id: <inbound@example.test>\r\nDate: Tue, 01 Dec 2026 10:00:00 +0000\r\nMIME-Version: 1.0\r\nContent-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain; charset=utf-8\r\n\r\nHello inbound\r\n--b\r\nContent-Type: text/html; charset=utf-8\r\n\r\n<p>Hello inbound</p>\r\n--b--\r\n";
        let parsed = parse_message(raw).unwrap();
        assert_eq!(parsed.subject, "Hello Inbound");
        assert_eq!(parsed.message_id.as_deref(), Some("<inbound@example.test>"));
        assert_eq!(parsed.from, "Sender <sender@example.test>");
        assert_eq!(parsed.text, "Hello inbound");
        assert_eq!(parsed.html, "<p>Hello inbound</p>");
        assert_eq!(
            parsed.raw_headers.get("Received"),
            Some(&Value::Array(vec![
                Value::String("from a.example".into()),
                Value::String("from b.example".into()),
            ]))
        );
    }

    #[test]
    fn clamps_future_date_header_to_server_time() {
        let now = DateTime::parse_from_rfc3339("2026-12-29T07:05:45Z")
            .unwrap()
            .naive_utc();
        let raw = b"From: sender@example.test\r\nTo: admin@passi.cloud\r\nDate: Tue, 29 Dec 2026 12:05:44 +0000\r\nSubject: Future\r\n\r\nhi\r\n";
        let parsed = parse_message_at(raw, now).unwrap();
        assert_eq!(parsed.received, now);
    }

    #[test]
    fn rejects_spoofed_self_and_local_domain_mail_and_allows_legitimate() {
        let local = vec!["passi.cloud".to_owned()];
        let rcpt = vec!["admin@passi.cloud".to_owned()];

        // Reproduces id=710 (self-spoof From: admin@passi.cloud -> admin@passi.cloud)
        let spam_710 = parse_message(
            b"From: admin@passi.cloud\r\nTo: admin@passi.cloud\r\nMessage-Id: <8e3f58ae679ff35a94281575ae3e49f6@passi.cloud>\r\nSubject: New message\r\n\r\nspam\r\n",
        )
        .unwrap();
        assert!(
            check_spoofing(false, &local, Some("admin@passi.cloud"), &rcpt, &spam_710).is_err()
        );
        assert!(check_spoofing(false, &[], Some("other@ext.test"), &rcpt, &spam_710).is_err());

        // Reproduces id=705 (external From, forged @passi.cloud Message-Id)
        let spam_705 = parse_message(
            b"From: civilizations@billncoo.com\r\nTo: admin@passi.cloud\r\nMessage-Id: <8696abbceb.c42c8e2d34a.ba9fb228686a1@passi.cloud>\r\nSubject: New message\r\n\r\nspam\r\n",
        )
        .unwrap();
        assert!(
            check_spoofing(
                false,
                &local,
                Some("civilizations@billncoo.com"),
                &rcpt,
                &spam_705
            )
            .is_err()
        );

        // Unauthenticated subdomain / local MAIL FROM
        let local_sub = parse_message(
            b"From: Fake <spoof@mail.passi.cloud>\r\nTo: admin@passi.cloud\r\nSubject: Hi\r\n\r\nx\r\n",
        )
        .unwrap();
        assert!(check_spoofing(false, &local, Some("bounce@ext.test"), &rcpt, &local_sub).is_err());

        // Authenticated local sender is allowed
        assert!(check_spoofing(true, &local, Some("admin@passi.cloud"), &rcpt, &spam_710).is_ok());

        // Legitimate external mail (GitHub)
        let github = parse_message(
            b"From: GitHub <noreply@github.com>\r\nTo: admin@passi.cloud\r\nMessage-Id: <abc@sharedworker.mail>\r\nSubject: Key added\r\n\r\nok\r\n",
        )
        .unwrap();
        assert!(check_spoofing(false, &local, Some("noreply@github.com"), &rcpt, &github).is_ok());

        // Legitimate Gmail-forwarded mail
        let forwarded = parse_message(
            b"From: Bauhof <klienditugi@bauhof.ee>\r\nTo: jetcarq@gmail.com\r\nMessage-Id: <123@bauhof.ee>\r\nSubject: Order\r\n\r\nok\r\n",
        )
        .unwrap();
        assert!(
            check_spoofing(
                false,
                &local,
                Some("jetcarq+caf_=admin=passi.cloud@gmail.com"),
                &rcpt,
                &forwarded
            )
            .is_ok()
        );
    }

    #[test]
    fn parses_proxy_v2_ipv4_ipv6_and_local() {
        let proxy_peer = IpAddr::V4(Ipv4Addr::new(172, 20, 0, 2));

        // IPv4 PROXY
        let mut pkt4 = Vec::new();
        pkt4.extend_from_slice(&PROXY_V2_SIG);
        pkt4.extend_from_slice(&[0x21, 0x11, 0x00, 0x0C]);
        pkt4.extend_from_slice(&[203, 0, 113, 42, 35, 228, 97, 211, 0xC0, 0x00, 0x00, 0x19]);
        let (client, proxy) = parse_proxy_v2_header(&pkt4, proxy_peer).unwrap();
        assert_eq!(client, IpAddr::V4(Ipv4Addr::new(203, 0, 113, 42)));
        assert_eq!(proxy, Some(proxy_peer));

        // IPv6 PROXY
        let src6 = Ipv6Addr::new(0x2001, 0xdb8, 0, 0, 0, 0, 0, 1);
        let dst6 = Ipv6Addr::LOCALHOST;
        let mut pkt6 = Vec::new();
        pkt6.extend_from_slice(&PROXY_V2_SIG);
        pkt6.extend_from_slice(&[0x21, 0x21, 0x00, 0x24]);
        pkt6.extend_from_slice(&src6.octets());
        pkt6.extend_from_slice(&dst6.octets());
        pkt6.extend_from_slice(&[0xC0, 0x00, 0x00, 0x19]);
        let (client, proxy) = parse_proxy_v2_header(&pkt6, proxy_peer).unwrap();
        assert_eq!(client, IpAddr::V6(src6));
        assert_eq!(proxy, Some(proxy_peer));

        // LOCAL command
        let mut pkt_local = Vec::new();
        pkt_local.extend_from_slice(&PROXY_V2_SIG);
        pkt_local.extend_from_slice(&[0x20, 0x00, 0x00, 0x00]);
        let (client, proxy) = parse_proxy_v2_header(&pkt_local, proxy_peer).unwrap();
        assert_eq!(client, proxy_peer);
        assert_eq!(proxy, Some(proxy_peer));

        // Invalid signature / version
        assert!(parse_proxy_v2_header(b"not proxy v2 header", proxy_peer).is_err());
    }

    #[tokio::test]
    async fn prefixed_stream_replays_buffered_bytes_first() {
        let inner: &[u8] = b"world";
        let mut stream = PrefixedStream::new(inner, b"hello ".to_vec());
        let mut out = String::new();
        stream.read_to_string(&mut out).await.unwrap();
        assert_eq!(out, "hello world");
    }
}
