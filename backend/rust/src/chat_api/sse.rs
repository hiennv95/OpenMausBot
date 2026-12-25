//! A decoded provider stream's SSE events, as Node's `sse-frames.ts` splits them: a blank line ends an event, and so
//! does a complete JSON value or `[DONE]`, since some providers never send the blank line.
use super::protocol::Fault;
use serde::de::IgnoredAny;

fn data_field(line: &str) -> Option<&str> {
    if line == "data" {
        return Some("");
    }
    let value = line.strip_prefix("data:")?;
    Some(value.strip_prefix(' ').unwrap_or(value))
}

fn is_json(text: &str) -> bool {
    // Validation only: nothing is built from the text here.
    serde_json::from_str::<IgnoredAny>(text).is_ok()
}

/// The joined `data:` fields of one event.
pub(super) fn frame_data(frame: &str) -> Option<String> {
    let data: Vec<&str> = frame.split('\n').filter_map(data_field).collect();
    (!data.is_empty()).then(|| data.join("\n").trim().to_owned())
}

pub(super) struct Frames {
    partial: String,
    lines: Vec<String>,
    data: Vec<String>,
    held: usize,
    after_cr: bool,
    max: usize,
    /// Bytes of a character split between two reads.
    split: Vec<u8>,
}

impl Frames {
    pub fn new(max: usize) -> Self {
        Self {
            partial: String::new(),
            lines: Vec::new(),
            data: Vec::new(),
            held: 0,
            after_cr: false,
            max,
            split: Vec::new(),
        }
    }

    /// `TextDecoder` in streaming mode.
    pub fn decode(&mut self, bytes: &[u8]) -> String {
        let mut all = std::mem::take(&mut self.split);
        all.extend_from_slice(bytes);
        let mut out = String::new();
        let mut rest = all.as_slice();
        loop {
            match std::str::from_utf8(rest) {
                Ok(text) => {
                    out.push_str(text);
                    return out;
                }
                Err(error) => {
                    let (good, bad) = rest.split_at(error.valid_up_to());
                    out.push_str(std::str::from_utf8(good).unwrap_or_default());
                    let Some(length) = error.error_len() else {
                        self.split = bad.to_vec();
                        return out;
                    };
                    out.push('\u{fffd}');
                    rest = &bad[length..];
                }
            }
        }
    }

    /// Text read but not given out yet.
    pub fn tail(&self) -> String {
        let mut tail: String = self.lines.iter().map(|line| format!("{line}\n")).collect();
        tail.push_str(&self.partial);
        tail
    }

    pub fn push(&mut self, chunk: &str) -> Result<Vec<String>, Fault> {
        let mut frames = Vec::new();
        if chunk.is_empty() {
            return Ok(frames);
        }
        let start = usize::from(self.after_cr && chunk.starts_with('\n'));
        self.after_cr = chunk.ends_with('\r');
        let added = chunk[start..].replace("\r\n", "\n").replace('\r', "\n");
        // A chunk without a line end only grows the unfinished line.
        if !added.contains('\n') {
            self.partial.push_str(&added);
        } else {
            let text = std::mem::take(&mut self.partial) + &added;
            let mut lines: Vec<&str> = text.split('\n').collect();
            self.partial = lines.pop().unwrap_or_default().to_owned();
            for line in lines {
                self.line(line, &mut frames)?;
            }
        }
        if self.held + self.partial.len() > self.max {
            return Err(too_long());
        }
        Ok(frames)
    }

    /// The stream closed: the held event, its unfinished last line included.
    pub fn end(&mut self) -> Result<Vec<String>, Fault> {
        let mut frames = Vec::new();
        let partial = std::mem::take(&mut self.partial);
        if !partial.is_empty() {
            self.line(&partial, &mut frames)?;
        }
        self.flush(&mut frames);
        Ok(frames)
    }

    fn line(&mut self, raw: &str, frames: &mut Vec<String>) -> Result<(), Fault> {
        let line = raw.trim_start();
        if line.trim().is_empty() {
            self.flush(frames);
            return Ok(());
        }
        let value = data_field(line);
        // A leading empty data field adds nothing to the event (a keepalive on some proxies).
        if self.data.is_empty() && value.is_some_and(|value| value.trim().is_empty()) {
            return Ok(());
        }
        if value.is_some_and(|value| value.trim() == "[DONE]") {
            self.flush(frames);
        }
        self.held += line.len() + 1;
        if self.held > self.max {
            return Err(too_long());
        }
        // A provider's `error:` line (llama.cpp) is read when it arrives.
        if line.starts_with("error:") {
            self.flush(frames);
            frames.push(line.to_owned());
            return Ok(());
        }
        self.lines.push(line.to_owned());
        let Some(value) = value else {
            return Ok(());
        };
        self.data.push(value.to_owned());
        let trimmed = value.trim_end();
        // Only a line closing a bracket can complete a multi-line value, so only then is the whole joined again.
        let complete = if self.data.len() == 1 {
            let first = trimmed.trim_start();
            first == "[DONE]"
                || !first.starts_with(['[', '{'])
                || (first.ends_with([']', '}']) && is_json(first))
        } else {
            trimmed.ends_with([']', '}']) && is_json(self.data.join("\n").trim())
        };
        if complete {
            frames.push(self.lines.join("\n"));
            self.reset();
        }
        Ok(())
    }

    fn flush(&mut self, frames: &mut Vec<String>) {
        if self.lines.is_empty() {
            return;
        }
        // Lines that do not join into one JSON value were separate events whose blank lines were left out.
        if self.data.len() > 1 && !is_json(self.data.join("\n").trim()) {
            frames.extend(
                self.lines
                    .iter()
                    .filter(|line| data_field(line).map(str::trim) != Some(""))
                    .cloned(),
            );
        } else {
            frames.push(self.lines.join("\n"));
        }
        self.reset();
    }

    fn reset(&mut self) {
        self.lines.clear();
        self.data.clear();
        self.held = 0;
    }
}

fn too_long() -> Fault {
    Fault::protocol("provider stream frame exceeded the size limit")
}
