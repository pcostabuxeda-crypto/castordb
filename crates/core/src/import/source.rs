//! Decode spreadsheet text before CSV parsing, keeping progress in source bytes.

use std::fs::File;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use encoding_rs::{Decoder, DecoderResult, Encoding, UTF_8};

use super::DELIMITERS;

pub(super) struct Source {
    file: BufReader<File>,
    decoder: Option<Decoder>,
    prefix_bytes: u64,
    consumed: u64,
    finished: bool,
    pub delimiter: Option<u8>,
}

impl Source {
    pub fn open(path: &Path) -> io::Result<Self> {
        let mut file = BufReader::new(File::open(path)?);
        let start = file.fill_buf()?;
        let (encoding, bom) = Encoding::for_bom(start).unwrap_or((UTF_8, 0));
        let utf16 = encoding != UTF_8;
        let width = if utf16 { 2 } else { 1 };
        // Inspect at most "sep=X\r\n". Only an exact ASCII directive is
        // consumed. The actual data always goes through strict decoding.
        let sample = &start[bom..start.len().min(bom + 7 * width)];
        let (prefix, _) = encoding.decode_without_bom_handling(sample);
        let directive = separator_line(prefix.as_bytes());
        let skip = bom + directive.map_or(0, |(_, len)| len * width);
        file.consume(skip);
        Ok(Self {
            file,
            decoder: utf16.then(|| encoding.new_decoder_without_bom_handling()),
            prefix_bytes: skip as u64,
            consumed: skip as u64,
            finished: false,
            delimiter: directive.map(|(delimiter, _)| delimiter),
        })
    }

    pub fn line_offset(&self) -> u64 {
        u64::from(self.delimiter.is_some())
    }

    pub fn progress(&self, csv_bytes: u64) -> u64 {
        if self.decoder.is_some() {
            // CSV positions count UTF-8 bytes. The decoder may be up to
            // one buffer ahead, but counts bytes from the original file.
            self.consumed
        } else {
            self.prefix_bytes + csv_bytes
        }
    }
}

fn separator_line(prefix: &[u8]) -> Option<(u8, usize)> {
    if !prefix.get(..4)?.eq_ignore_ascii_case(b"sep=") {
        return None;
    }
    let delimiter = *prefix.get(4)?;
    if !DELIMITERS.contains(&delimiter) {
        return None;
    }
    let len = match &prefix[5..] {
        [b'\r', b'\n', ..] => 7,
        [b'\r' | b'\n', ..] => 6,
        _ => return None,
    };
    Some((delimiter, len))
}

impl Read for Source {
    fn read(&mut self, out: &mut [u8]) -> io::Result<usize> {
        let Some(decoder) = &mut self.decoder else {
            return self.file.read(out);
        };
        if out.is_empty() || self.finished {
            return Ok(0);
        }
        loop {
            let input = self.file.fill_buf()?;
            let last = input.is_empty();
            let (result, read, written) = decoder.decode_to_utf8_without_replacement(input, out, last);
            self.file.consume(read);
            self.consumed += read as u64;
            match result {
                DecoderResult::Malformed(..) => {
                    return Err(io::Error::new(
                        io::ErrorKind::InvalidData,
                        format!(
                            "invalid UTF-16 near byte {}. Save the file as CSV UTF-8 and try again",
                            self.consumed
                        ),
                    ));
                }
                DecoderResult::OutputFull if written == 0 => {
                    return Err(io::Error::other("CSV buffer too small for a Unicode character"));
                }
                DecoderResult::InputEmpty => self.finished = last,
                DecoderResult::OutputFull => {}
            }
            if written != 0 || self.finished {
                return Ok(written);
            }
        }
    }
}
