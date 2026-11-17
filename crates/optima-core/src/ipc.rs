//! The app ↔ elevated helper protocol (Optima.Core.Ipc): frames of a 4-byte little-endian length and
//! compact camelCase JSON, at most 1 MiB, over a named pipe.

use std::io::{self, Read, Write};

use indexmap::IndexMap;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::json::{self, stj_enum};

pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

stj_enum! {
    /// Everything the helper does for the app. (0.8.8's StartHardwareStream/StopHardwareStream are
    /// gone: without LibreHardwareMonitor every reading works without administrator rights.)
    pub enum IpcCommand {
        Ping,
        EnableDevice,
        DisableDevice,
        RestartDevice,
        WriteVddPipe,
        StartEtw,
        StopEtw,
        RunEtwProbe,
        ReadBcdVirtualization,
        InstallDriver,
        UninstallDriver,
        EnsureVddSettings,
        ApplyTweakValues,
        EnableWindowsFeature,
        StartStandbyCleaner,
        StopStandbyCleaner,
        PurgeStandbyList,
        LaunchShield,
        RunLatencyScan,
        Shutdown,
    }
}

pub type IpcArgs = IndexMap<String, String>;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcRequest {
    pub command: IpcCommand,
    #[serde(default)]
    pub args: IpcArgs,
    #[serde(default)]
    pub request_id: i32,
}

impl IpcRequest {
    pub fn new(command: IpcCommand) -> Self {
        Self { command, args: IpcArgs::new(), request_id: 0 }
    }

    pub fn arg(mut self, key: &str, value: impl Into<String>) -> Self {
        self.args.insert(key.into(), value.into());
        self
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcResponse {
    pub success: bool,
    #[serde(default)]
    pub error: String,
    #[serde(default)]
    pub error_detail: String,
    #[serde(default)]
    pub data: IpcArgs,
    #[serde(default)]
    pub request_id: i32,
}

impl IpcResponse {
    pub fn ok() -> Self {
        Self { success: true, ..Default::default() }
    }

    pub fn fail(error: impl Into<String>) -> Self {
        Self { success: false, error: error.into(), ..Default::default() }
    }
}

/// Something the helper reports without being asked.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcEvent {
    pub kind: String,
    #[serde(default)]
    pub data: IpcArgs,
}

/// What the helper writes: a response or an event.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct IpcEnvelope {
    #[serde(default)]
    pub response: Option<IpcResponse>,
    #[serde(default)]
    pub event: Option<IpcEvent>,
}

fn invalid(message: String) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, message)
}

/// Header and payload in one write, then a flush.
pub fn write_frame<T: Serialize>(stream: &mut impl Write, message: &T) -> io::Result<()> {
    let body = json::to_compact(message);
    if body.len() > MAX_FRAME_BYTES {
        return Err(invalid(format!("IPC frame too large ({} bytes).", body.len())));
    }
    let mut frame = Vec::with_capacity(body.len() + 4);
    frame.extend_from_slice(&(body.len() as i32).to_le_bytes());
    frame.extend_from_slice(&body);
    stream.write_all(&frame)?;
    stream.flush()
}

/// The next frame, or none when the stream ended cleanly between frames.
pub fn read_frame<T: DeserializeOwned>(stream: &mut impl Read) -> io::Result<Option<T>> {
    let mut header = [0u8; 4];
    if !read_exactly_or_eof(stream, &mut header)? {
        return Ok(None);
    }
    let length = i32::from_le_bytes(header);
    if length <= 0 || length as usize > MAX_FRAME_BYTES {
        return Err(invalid(format!("Invalid IPC frame length {length}.")));
    }
    let mut payload = vec![0u8; length as usize];
    if !read_exactly_or_eof(stream, &mut payload)? {
        return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IPC stream ended mid-frame."));
    }
    match json::from_slice::<T>(&payload) {
        Ok(Some(v)) => Ok(Some(v)),
        Ok(None) => Err(invalid("IPC frame deserialized to null.".into())),
        Err(e) => Err(invalid(e.to_string())),
    }
}

fn read_exactly_or_eof(stream: &mut impl Read, buffer: &mut [u8]) -> io::Result<bool> {
    let mut read = 0;
    while read < buffer.len() {
        match stream.read(&mut buffer[read..]) {
            Ok(0) if read == 0 => return Ok(false),
            Ok(0) => return Err(io::Error::new(io::ErrorKind::UnexpectedEof, "IPC stream ended mid-frame.")),
            Ok(n) => read += n,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e),
        }
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    #[test]
    fn frames_round_trip_with_the_0_8_8_shape() {
        let request = IpcRequest { request_id: 7, ..IpcRequest::new(IpcCommand::WriteVddPipe).arg("command", "RELOAD_DRIVER") };
        let mut buf = Vec::new();
        write_frame(&mut buf, &request).unwrap();
        let body = &buf[4..];
        assert_eq!(i32::from_le_bytes(buf[..4].try_into().unwrap()) as usize, body.len());
        assert_eq!(std::str::from_utf8(body).unwrap(), r#"{"command":"WriteVddPipe","args":{"command":"RELOAD_DRIVER"},"requestId":7}"#);

        let mut cursor = Cursor::new(buf);
        assert_eq!(read_frame::<IpcRequest>(&mut cursor).unwrap(), Some(request));
        assert_eq!(read_frame::<IpcRequest>(&mut cursor).unwrap(), None, "a clean end between frames");
    }

    #[test]
    fn bad_frames_are_errors() {
        for header in [0i32, -1, (MAX_FRAME_BYTES + 1) as i32] {
            let mut c = Cursor::new(header.to_le_bytes().to_vec());
            assert_eq!(read_frame::<IpcRequest>(&mut c).unwrap_err().kind(), io::ErrorKind::InvalidData);
        }
        let mut cut = 10i32.to_le_bytes().to_vec();
        cut.extend_from_slice(b"{\"a\"");
        assert_eq!(read_frame::<IpcRequest>(&mut Cursor::new(cut)).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let mut half_header = Cursor::new(vec![1u8, 0]);
        assert_eq!(read_frame::<IpcRequest>(&mut half_header).unwrap_err().kind(), io::ErrorKind::UnexpectedEof);
        let mut null = 4i32.to_le_bytes().to_vec();
        null.extend_from_slice(b"null");
        assert!(read_frame::<IpcRequest>(&mut Cursor::new(null)).is_err());
        let huge = "x".repeat(MAX_FRAME_BYTES);
        assert!(write_frame(&mut Vec::new(), &huge).is_err());
    }

    #[test]
    fn a_response_or_an_event_in_an_envelope() {
        let e = IpcEnvelope { event: Some(IpcEvent { kind: "etw".into(), data: IpcArgs::new() }), response: None };
        let mut buf = Vec::new();
        write_frame(&mut buf, &e).unwrap();
        assert_eq!(&buf[4..], br#"{"response":null,"event":{"kind":"etw","data":{}}}"#);
        assert_eq!(read_frame::<IpcEnvelope>(&mut Cursor::new(buf)).unwrap(), Some(e));
    }
}
