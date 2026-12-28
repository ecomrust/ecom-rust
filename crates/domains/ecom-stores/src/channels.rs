use uuid::Uuid;

#[derive(Clone, Debug)]
pub struct ChannelRef {
    pub id: Uuid,
    pub code: String,
    pub active: bool,
    pub is_default: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ChannelError {
    Mismatch,
    NotFound,
    Inactive,
}

impl ChannelError {
    pub fn code(&self) -> &'static str {
        match self {
            Self::Mismatch => "channel_mismatch",
            Self::NotFound => "channel_not_found",
            Self::Inactive => "channel_inactive",
        }
    }
}

/// Resolve the request channel. A bound key wins; otherwise the header, then the store default.
pub fn resolve_channel(
    channels: &[ChannelRef],
    bound: Option<Uuid>,
    header: Option<&str>,
) -> Result<Uuid, ChannelError> {
    if let Some(bound_id) = bound {
        let channel = channels
            .iter()
            .find(|channel| channel.id == bound_id)
            .ok_or(ChannelError::Inactive)?;
        if !channel.active {
            return Err(ChannelError::Inactive);
        }
        if let Some(raw) = header {
            // An empty header is unknown, including on a bound key.
            if raw.is_empty() {
                return Err(ChannelError::NotFound);
            }
            if !header_matches(channel, raw) {
                return Err(ChannelError::Mismatch);
            }
        }
        return Ok(channel.id);
    }

    if let Some(raw) = header {
        if raw.is_empty() {
            return Err(ChannelError::NotFound);
        }
        let channel = channels
            .iter()
            .find(|channel| header_matches(channel, raw))
            .ok_or(ChannelError::NotFound)?;
        if !channel.active {
            return Err(ChannelError::Inactive);
        }
        return Ok(channel.id);
    }

    let channel = channels
        .iter()
        .find(|channel| channel.is_default)
        .ok_or(ChannelError::NotFound)?;
    if !channel.active {
        return Err(ChannelError::Inactive);
    }
    Ok(channel.id)
}

fn header_matches(channel: &ChannelRef, raw: &str) -> bool {
    channel.code == raw || channel.id.to_string() == raw
}
