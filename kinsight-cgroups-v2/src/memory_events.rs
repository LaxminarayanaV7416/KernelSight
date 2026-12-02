use kinsight_common::{KinsightDataParserTrait, KinsightReader, Result};
use std::mem::swap;
use std::path::PathBuf;
/*
populated
    1 if the cgroup or its descendants contains any live processes; otherwise, 0.
frozen
    1 if the cgroup is frozen; otherwise, 0.
 */

#[derive(Debug, Default, Clone, Copy)]
pub struct CgroupFSV2MemoryEventFields {
    pub low: u64,
    pub high: u64,
    pub max: u64,
    pub oom: u64,
    pub oom_kill: u64,
    pub oom_group_kill: u64,
    pub sock_throttled: u64,
}

pub struct CgroupFSV2MemoryEventReader {
    reader: KinsightReader<256>,
    values: Box<CgroupFSV2MemoryEventFields>,
    previous_values: Box<CgroupFSV2MemoryEventFields>,
}

impl CgroupFSV2MemoryEventReader {
    pub fn new(path: &PathBuf) -> Result<Self> {
        Ok(Self {
            reader: KinsightReader::new(path)?,
            values: Box::new(CgroupFSV2MemoryEventFields::default()),
            previous_values: Box::new(CgroupFSV2MemoryEventFields::default()),
        })
    }

    #[inline]
    fn set_field(&mut self, field: usize, value: u64) {
        match field {
            1 => self.values.low = value,
            2 => self.values.high = value,
            3 => self.values.max = value,
            4 => self.values.oom = value,
            5 => self.values.oom_kill = value,
            6 => self.values.oom_group_kill = value,
            7 => self.values.sock_throttled = value,
            _ => {}
        }
    }

    #[inline]
    fn field_from_key(key: &[u8]) -> usize {
        match key {
            b"low" => 1,
            b"high" => 2,
            b"max" => 3,
            b"oom" => 4,
            b"oom_kill" => 5,
            b"oom_group_kill" => 6,
            b"sock_throttled" => 7,
            _ => 0,
        }
    }
}

impl KinsightDataParserTrait<CgroupFSV2MemoryEventFields> for CgroupFSV2MemoryEventReader {
    fn read_and_parse(&mut self) -> bool {
        let read_status = self.reader.read();
        if read_status {
            swap(&mut self.values, &mut self.previous_values);
            self.parse_buffer();
        }
        read_status
    }

    fn values(&self) -> &CgroupFSV2MemoryEventFields {
        &self.values
    }

    fn prev_values(&self) -> &CgroupFSV2MemoryEventFields {
        &self.previous_values
    }

    fn parse_buffer(&mut self) {
        let buffer_len = self.reader.buffer_len;

        // values contains an older sample after read_and_parse swaps the boxes.
        // Reset it so fields omitted by this kernel do not retain stale values.
        *self.values = CgroupFSV2MemoryEventFields::default();

        if buffer_len == 0 {
            return;
        }

        let mut line_start = 0usize;
        let mut field = 0usize;
        let mut key_finished = false;

        let mut value_started = false;
        let mut value_finished = false;
        let mut value = 0u64;
        let mut digit_count = 0usize;
        let mut valid = true;

        for index in 0..buffer_len {
            let byte = self.reader.buffer[index];

            if matches!(byte, b'\n' | b'\0') {
                if field > 0 && value_started {
                    let parsed_value = if valid && digit_count > 0 { value } else { 0 };

                    self.set_field(field, parsed_value);
                }

                line_start = index + 1;
                field = 0;
                key_finished = false;
                value_started = false;
                value_finished = false;
                value = 0;
                digit_count = 0;
                valid = true;

                continue;
            }

            if !key_finished {
                if matches!(byte, b' ' | b'\t') {
                    field = Self::field_from_key(&self.reader.buffer[line_start..index]);
                    key_finished = true;
                }

                continue;
            }

            // Ignore fields introduced by newer kernels.
            if field == 0 || value_finished {
                continue;
            }

            match byte {
                b'0'..=b'9' => {
                    value_started = true;
                    digit_count += 1;

                    // Keep the existing maximum token length.
                    if digit_count > 20 {
                        valid = false;
                        continue;
                    }

                    let digit = u64::from(byte - b'0');

                    value = match value
                        .checked_mul(10)
                        .and_then(|current| current.checked_add(digit))
                    {
                        Some(value) => value,
                        None => {
                            valid = false;
                            continue;
                        }
                    };
                }

                byte if byte.is_ascii_whitespace() => {
                    if value_started {
                        value_finished = true;
                    }
                }

                _ if value_started => {
                    value_finished = true;
                    valid = false;
                }

                _ => {
                    valid = false;
                    value_finished = true;
                }
            }
        }

        // Handle input without a trailing newline or NUL.
        if field > 0 && value_started {
            let parsed_value = if valid && digit_count > 0 { value } else { 0 };

            self.set_field(field, parsed_value);
        }
    }
}
