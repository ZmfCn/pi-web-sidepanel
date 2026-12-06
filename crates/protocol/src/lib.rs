use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{env, io, path::PathBuf, time::Duration};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

pub const VERSION: u8 = 1;
pub const MAX_FRAME: usize = 256 * 1024;
pub const READ_TIMEOUT: Duration = Duration::from_secs(5);
pub const IO_TIMEOUT: Duration = Duration::from_secs(2);
pub const HOST_NAME: &str = "io.browser_chat_sidepanel.browser";
pub const EXTENSION_ORIGIN: &str = "chrome-extension://dacbjclpcfigfphojnokdmfcdjlnhmnm/";

pub fn home() -> io::Result<PathBuf> {
    env::var_os("HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "HOME must be an absolute path"))
}

pub fn socket_path() -> io::Result<PathBuf> {
    Ok(home()?.join(".browser-chat-sidepanel/run.sock"))
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Operation {
    Status,
    Text,
    Selection,
}

impl Operation {
    pub fn char_limit(self) -> usize {
        match self {
            Self::Status => 0,
            Self::Text => 20_000,
            Self::Selection => 8_000,
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum Hello {
    Client { version: u8, operation: Operation },
    Browser { version: u8 },
}

#[derive(Clone, Copy, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ErrorCode {
    Usage,
    ServiceUnavailable,
    NoPanel,
    PanelTaken,
    Busy,
    Timeout,
    NotFocused,
    NoTab,
    RestrictedPage,
    PageChanged,
    NoSelection,
    NoText,
    Protocol,
}

impl ErrorCode {
    pub fn message(self) -> &'static str {
        match self {
            Self::Usage => "Usage: browser-chat status | page text | page selection",
            Self::ServiceUnavailable => "Local service is unavailable; start browser-chatd serve.",
            Self::NoPanel => "Open the Browser Chat Side Panel in Chrome.",
            Self::PanelTaken => "Another Chrome side panel is already connected.",
            Self::Busy => "Another browser read is in progress; try again.",
            Self::Timeout => "The browser did not respond before the read deadline.",
            Self::NotFocused => "Focus the Chrome window hosting the side panel.",
            Self::NoTab => "The connected Chrome window has no active tab.",
            Self::RestrictedPage => {
                "Chrome does not allow reading this page, or the page is excluded."
            }
            Self::PageChanged => "The active page or window changed during the read; try again.",
            Self::NoSelection => "No readable text is selected in the main document.",
            Self::NoText => "No readable text was found in the main document.",
            Self::Protocol => "Incompatible or invalid browser bridge message.",
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Page {
    pub title: String,
    pub url: String,
    pub text: String,
    pub truncated: bool,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Failure {
    pub code: ErrorCode,
    pub message: String,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(untagged, deny_unknown_fields)]
pub enum Output {
    Error { error: Failure },
    Status { service: bool, panel: bool },
    Page(Page),
}

impl Output {
    pub fn error(code: ErrorCode) -> Self {
        Self::Error {
            error: Failure {
                code,
                message: code.message().into(),
            },
        }
    }
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceMessage {
    Ready { version: u8 },
    Read { id: String, operation: Operation },
    Cancel { id: String },
    Reply { output: Output },
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct BrowserReply {
    pub id: String,
    pub result: BrowserResult,
}

#[derive(Debug, Deserialize, Serialize)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum BrowserResult {
    Page { page: Page },
    Error { code: ErrorCode },
}

impl BrowserResult {
    pub fn into_output(self, operation: Operation) -> Output {
        match self {
            Self::Page { page }
                if !page.text.is_empty()
                    && page.text.chars().count() <= operation.char_limit()
                    && page.title.chars().count() <= 512
                    && page.url.chars().count() <= 4096
                    && (page.url.starts_with("http://") || page.url.starts_with("https://"))
                    && !page.url.contains(['?', '#'])
                    && !page.url.split('/').nth(2).unwrap_or_default().contains('@') =>
            {
                Output::Page(page)
            }
            Self::Error {
                code:
                    code @ (ErrorCode::NotFocused
                    | ErrorCode::NoTab
                    | ErrorCode::RestrictedPage
                    | ErrorCode::PageChanged
                    | ErrorCode::NoSelection
                    | ErrorCode::NoText),
            } => Output::error(code),
            _ => Output::error(ErrorCode::Protocol),
        }
    }
}

fn invalid() -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, "invalid bridge frame")
}

fn length(header: [u8; 4]) -> io::Result<usize> {
    let len = u32::from_ne_bytes(header) as usize;
    if (1..=MAX_FRAME).contains(&len) {
        Ok(len)
    } else {
        Err(invalid())
    }
}

fn encode(value: &impl Serialize) -> io::Result<Vec<u8>> {
    let data = serde_json::to_vec(value).map_err(|_| invalid())?;
    let header = (data.len() as u32).to_ne_bytes();
    length(header)?;
    let mut frame = Vec::with_capacity(4 + data.len());
    frame.extend_from_slice(&header);
    frame.extend_from_slice(&data);
    Ok(frame)
}

pub async fn read<T: DeserializeOwned>(reader: &mut (impl AsyncRead + Unpin)) -> io::Result<T> {
    let mut header = [0; 4];
    reader.read_exact(&mut header).await?;
    let mut bytes = vec![0; length(header)?];
    reader.read_exact(&mut bytes).await?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

pub async fn write(
    writer: &mut (impl AsyncWrite + Unpin),
    value: &impl Serialize,
) -> io::Result<()> {
    writer.write_all(&encode(value)?).await
}

// Chrome's Native Messaging stdio and our local socket use the same bounded,
// native-endian length prefix. The host still validates both sides' JSON types.
pub fn read_sync<T: DeserializeOwned>(reader: &mut impl io::Read) -> io::Result<T> {
    let mut header = [0; 4];
    reader.read_exact(&mut header)?;
    let mut bytes = vec![0; length(header)?];
    reader.read_exact(&mut bytes)?;
    serde_json::from_slice(&bytes).map_err(|_| invalid())
}

pub fn write_sync(writer: &mut impl io::Write, value: &impl Serialize) -> io::Result<()> {
    writer.write_all(&encode(value)?)?;
    writer.flush()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn framing_checks_length_and_payload() {
        let mut bytes = Vec::new();
        write_sync(&mut bytes, &Hello::Browser { version: VERSION }).unwrap();
        assert_eq!(
            u32::from_ne_bytes(bytes[..4].try_into().unwrap()) as usize,
            bytes.len() - 4
        );
        assert!(matches!(
            read_sync(&mut bytes.as_slice()),
            Ok(Hello::Browser { version: VERSION })
        ));
        assert!(read_sync::<Hello>(&mut &bytes[..5]).is_err());
        let oversized = ((MAX_FRAME + 1) as u32).to_ne_bytes();
        assert_eq!(
            read_sync::<Hello>(&mut oversized.as_slice())
                .unwrap_err()
                .kind(),
            io::ErrorKind::InvalidData
        );
    }

    #[test]
    fn rejects_agent_controlled_extra_fields() {
        assert!(
            serde_json::from_str::<Hello>(
                r#"{"type":"client","version":1,"operation":"text","tab_id":1}"#
            )
            .is_err()
        );
    }
}
