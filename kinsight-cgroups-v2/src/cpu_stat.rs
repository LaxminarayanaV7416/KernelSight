use kinsight_common::{KinsightDataParserTrait, KinsightReader, Result};
use std::mem::swap;
use std::path::PathBuf;

/*
populated
    1 if the cgroup or its descendants contains any live processes; otherwise, 0.
frozen
    1 if the cgroup is frozen; otherwise, 0.
 */

pub struct CgroupFSV2CPUStatReader {
    reader: KinsightReader<512>,
    values: Box<CgroupFSV2CPUStatFields>,
    previous_values: Box<CgroupFSV2CPUStatFields>,
}

#[derive(Debug, Default, Clone, Copy)]
pub struct CgroupFSV2CPUStatFields {
    pub usage_usec: u64,
    pub user_usec: u64,
    pub system_usec: u64,
    pub nice_usec: u64,
    pub core_sched_force_idle_usec: u64,
    pub nr_periods: u64,
    pub nr_throttled: u64,
    pub throttled_usec: u64,
    pub nr_bursts: u64,
    pub burst_usec: u64,
}

impl CgroupFSV2CPUStatReader {
    pub fn new(path: &PathBuf) -> Result<Self> {
        Ok(Self {
            reader: KinsightReader::new(path)?,
            values: Box::new(CgroupFSV2CPUStatFields::default()),
            previous_values: Box::new(CgroupFSV2CPUStatFields::default()),
        })
    }

    #[inline]
    fn set_field(&mut self, field: usize, value: u64) {
        match field {
            1 => self.values.usage_usec = value,
            2 => self.values.user_usec = value,
            3 => self.values.system_usec = value,
            4 => self.values.nice_usec = value,
            5 => self.values.core_sched_force_idle_usec = value,
            6 => self.values.nr_periods = value,
            7 => self.values.nr_throttled = value,
            8 => self.values.throttled_usec = value,
            9 => self.values.nr_bursts = value,
            10 => self.values.burst_usec = value,
            _ => {}
        }
    }

    #[inline]
    fn field_from_key(key: &[u8]) -> usize {
        match key {
            b"usage_usec" => 1,
            b"user_usec" => 2,
            b"system_usec" => 3,
            b"nice_usec" => 4,
            b"core_sched.force_idle_usec" => 5,
            b"nr_periods" => 6,
            b"nr_throttled" => 7,
            b"throttled_usec" => 8,
            b"nr_bursts" => 9,
            b"burst_usec" => 10,
            _ => 0,
        }
    }
}

impl KinsightDataParserTrait<CgroupFSV2CPUStatFields> for CgroupFSV2CPUStatReader {
    fn read_and_parse(&mut self) -> bool {
        let read_status = self.reader.read();
        if read_status {
            swap(&mut self.values, &mut self.previous_values);
            self.parse_buffer();
        }
        read_status
    }

    fn values(&self) -> &CgroupFSV2CPUStatFields {
        &self.values
    }

    fn prev_values(&self) -> &CgroupFSV2CPUStatFields {
        &self.previous_values
    }

    fn parse_buffer(&mut self) {
        let buffer_len = self.reader.buffer_len;

        // values contains an older sample after the swap in read_and_parse.
        // Reset it so fields omitted by the current kernel remain zero.
        *self.values = CgroupFSV2CPUStatFields::default();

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

            // Ignore unknown fields added by future kernels.
            if field == 0 || value_finished {
                continue;
            }

            match byte {
                b'0'..=b'9' => {
                    value_started = true;
                    digit_count += 1;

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
