use ecom_plugin_sdk::ecom::plugin::context::now;
use ecom_plugin_sdk::ecom::plugin::core_services::{SmtpMessage, smtp_send};
use ecom_plugin_sdk::prelude::*;

struct Email;

impl Plugin for Email {}

const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

fn base64(bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len().div_ceil(3) * 4);
    for chunk in bytes.chunks(3) {
        let n = (u32::from(chunk[0]) << 16)
            | (u32::from(*chunk.get(1).unwrap_or(&0)) << 8)
            | u32::from(*chunk.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= chunk.len() {
                out.push(ALPHABET[(n >> (18 - 6 * i)) as usize & 63] as char);
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// A header value on one line, so no value can start another header.
fn line(value: &str) -> String {
    value
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}

/// An RFC 2047 encoded header value when it is not plain ASCII.
fn encoded(value: &str) -> String {
    let value = line(value);
    if value.is_ascii() && !value.contains("=?") {
        return value;
    }
    let mut words = Vec::new();
    let mut rest = value.as_str();
    while !rest.is_empty() {
        let mut end = rest.len().min(45);
        while !rest.is_char_boundary(end) {
            end -= 1;
        }
        words.push(format!("=?UTF-8?B?{}?=", base64(&rest.as_bytes()[..end])));
        rest = &rest[end..];
    }
    words.join("\r\n ")
}

fn mailbox(m: &Mailbox) -> String {
    let address = line(&m.address);
    match m.name.as_deref().filter(|n| !n.trim().is_empty()) {
        Some(name) => {
            let name = encoded(name);
            if name.starts_with("=?") {
                format!("{name} <{address}>")
            } else {
                format!("\"{}\" <{address}>", name.replace('\\', "\\\\").replace('"', "\\\""))
            }
        }
        None => address,
    }
}

fn mailboxes(list: &[Mailbox]) -> String {
    list.iter().map(mailbox).collect::<Vec<_>>().join(",\r\n ")
}

fn header(out: &mut String, name: &str, value: &str) {
    out.push_str(name);
    out.push_str(": ");
    out.push_str(value);
    out.push_str("\r\n");
}

fn body(out: &mut String, content_type: &str, bytes: &[u8]) {
    header(out, "Content-Type", content_type);
    header(out, "Content-Transfer-Encoding", "base64");
    out.push_str("\r\n");
    let data = base64(bytes);
    for chunk in data.as_bytes().chunks(76) {
        out.push_str(std::str::from_utf8(chunk).unwrap_or_default());
        out.push_str("\r\n");
    }
}

/// RFC 5322 date for Unix milliseconds.
fn date(ms: i64) -> String {
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];
    let secs = ms.div_euclid(1000);
    let days = secs.div_euclid(86_400);
    let time = secs.rem_euclid(86_400);
    // Civil date from days since 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} +0000",
        DAYS[days.rem_euclid(7) as usize],
        day,
        MONTHS[(month - 1) as usize],
        year,
        time / 3600,
        time % 3600 / 60,
        time % 60
    )
}

fn mime(message: &Message, id: &str, domain: &str) -> Vec<u8> {
    let mut out = String::new();
    header(&mut out, "From", &mailbox(&message.from));
    header(&mut out, "To", &mailboxes(&message.to));
    if !message.cc.is_empty() {
        header(&mut out, "Cc", &mailboxes(&message.cc));
    }
    if let Some(reply) = &message.reply_to {
        header(&mut out, "Reply-To", &mailbox(reply));
    }
    header(&mut out, "Subject", &encoded(&message.subject));
    header(&mut out, "Date", &date(now()));
    header(&mut out, "Message-ID", &format!("<{id}@{domain}>"));
    header(&mut out, "MIME-Version", "1.0");
    for (name, value) in &message.headers {
        let valid = !name.is_empty() && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-');
        let lower = name.to_ascii_lowercase();
        let reserved = matches!(
            lower.as_str(),
            "from" | "to" | "cc" | "bcc" | "reply-to" | "subject" | "date" | "message-id" | "mime-version" | "sender"
        ) || lower.starts_with("content-");
        if valid && !reserved {
            header(&mut out, name, &encoded(value));
        }
    }
    let outer = format!("mixed-{id}");
    let inner = format!("alt-{id}");
    if !message.attachments.is_empty() {
        header(&mut out, "Content-Type", &format!("multipart/mixed; boundary=\"{outer}\""));
        out.push_str(&format!("\r\n--{outer}\r\n"));
    }
    let text = message.text.as_deref();
    let html = message.html.as_deref();
    match (text, html) {
        (Some(text), Some(html)) => {
            header(&mut out, "Content-Type", &format!("multipart/alternative; boundary=\"{inner}\""));
            out.push_str(&format!("\r\n--{inner}\r\n"));
            body(&mut out, "text/plain; charset=utf-8", text.as_bytes());
            out.push_str(&format!("--{inner}\r\n"));
            body(&mut out, "text/html; charset=utf-8", html.as_bytes());
            out.push_str(&format!("--{inner}--\r\n"));
        }
        (_, Some(html)) => body(&mut out, "text/html; charset=utf-8", html.as_bytes()),
        (text, None) => body(&mut out, "text/plain; charset=utf-8", text.unwrap_or_default().as_bytes()),
    }
    if !message.attachments.is_empty() {
        for file in &message.attachments {
            out.push_str(&format!("--{outer}\r\n"));
            let name = line(&file.filename).replace(['"', '\\'], "_");
            header(&mut out, "Content-Disposition", &format!("attachment; filename=\"{name}\""));
            body(&mut out, &line(&file.content_type), &file.body);
        }
        out.push_str(&format!("--{outer}--\r\n"));
    }
    out.into_bytes()
}

impl EmailDeliveryProvider for Email {
    fn send(ctx: CallContext, _binding: Binding, message: Message) -> Result<Receipt, PluginError> {
        let id: String = ctx
            .idempotency_key
            .chars()
            .filter(|c| c.is_ascii_alphanumeric() || *c == '-')
            .take(64)
            .collect();
        let id = if id.is_empty() { format!("ecom-{}", now()) } else { id };
        let domain = message.from.address.rsplit_once('@').map_or("localhost", |(_, d)| d).to_string();
        let domain = line(&domain);
        let to = message
            .to
            .iter()
            .chain(&message.cc)
            .chain(&message.bcc)
            .map(|m| m.address.clone())
            .collect();
        let smtp = SmtpMessage {
            // An empty host selects the installation relay.
            host: String::new(),
            port: 0,
            username: None,
            password_secret: None,
            from: message.from.address.clone(),
            to,
            mime: mime(&message, &id, &domain),
        };
        let message_id = smtp_send(&smtp).map_err(|err| match err {
            HostError::Invalid(fields) => PluginError::Invalid(fields),
            HostError::Unavailable(reason) | HostError::Denied(reason) | HostError::LimitExceeded(reason) => {
                PluginError::Unavailable(reason)
            }
            HostError::Timeout => PluginError::Unavailable("smtp timed out".into()),
            _ => PluginError::Unavailable("smtp delivery failed".into()),
        })?;
        Ok(Receipt { message_id })
    }
}

ecom_plugin_sdk::export_plugin!(Email);
