use serde::{Serialize, Serializer};

pub const DLC_LENGTHS: [usize; 16] = [0, 1, 2, 3, 4, 5, 6, 7, 8, 12, 16, 20, 24, 32, 48, 64];
pub const HEADER_SIZE: usize = 6;
pub const RECEIVE_SIZE: usize = 0x4000;
pub const TX_SOFT_LIMIT: usize = 0x100;
pub const BUS_OFFSET: u32 = 4;

#[derive(Debug, thiserror::Error)]
pub enum EncodeError<E> {
    #[error("unsupported CAN payload length {0}")]
    Length(usize),
    #[error("CAN transport write failed: {0}")]
    Write(E),
}

pub struct Encoder {
    bus_offset: u32,
    buffer: [u8; TX_SOFT_LIMIT * 2],
    used: usize,
}

impl Encoder {
    pub fn new(bus_offset: u32) -> Self {
        Self {
            bus_offset,
            buffer: [0; TX_SOFT_LIMIT * 2],
            used: 0,
        }
    }

    pub fn push<E>(
        &mut self,
        address: u32,
        source: u8,
        data: &[u8],
        write: &mut impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), EncodeError<E>> {
        let source = u32::from(source);
        if source < self.bus_offset || source >= self.bus_offset.wrapping_add(BUS_OFFSET) {
            return Ok(());
        }
        let code = DLC_LENGTHS
            .iter()
            .position(|length| *length == data.len())
            .ok_or(EncodeError::Length(data.len()))?;
        let position = self.used;
        self.buffer[position] = ((code as u8) << 4) | (((source - self.bus_offset) as u8) << 1);
        let address_flags = (address << 3) | (u32::from(address >= 0x800) << 2);
        self.buffer[position + 1..position + 5].copy_from_slice(&address_flags.to_le_bytes());
        self.buffer[position + 5] = 0;
        self.used += HEADER_SIZE + data.len();
        self.buffer[position + HEADER_SIZE..self.used].copy_from_slice(data);
        self.buffer[position + 5] = checksum(&self.buffer[position..self.used]);
        if self.used >= TX_SOFT_LIMIT {
            self.finish(write)?;
        }
        Ok(())
    }

    pub fn finish<E>(
        &mut self,
        write: &mut impl FnMut(&[u8]) -> Result<(), E>,
    ) -> Result<(), EncodeError<E>> {
        if self.used != 0 {
            write(&self.buffer[..self.used]).map_err(EncodeError::Write)?;
            self.used = 0;
        }
        Ok(())
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Frame {
    pub address: u32,
    pub src: u64,
    /// The payload at the front; the rest is unused (inline, no heap
    /// allocation per received CAN FD frame, as upstream pandad).
    pub data: [u8; 64],
    /// Number of valid bytes in `data` (a DLC length, at most 64).
    pub len: u8,
}

impl Frame {
    #[must_use]
    pub fn payload(&self) -> &[u8] {
        &self.data[..usize::from(self.len).min(self.data.len())]
    }
}

impl Serialize for Frame {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut state = serializer.serialize_struct("Frame", 3)?;
        state.serialize_field("address", &self.address)?;
        state.serialize_field("src", &self.src)?;
        state.serialize_field("data", self.payload())?;
        state.end()
    }
}

#[derive(Debug, thiserror::Error)]
#[error("CAN receive buffer capacity exceeded")]
pub struct ReceiveCapacity;

pub struct Decoder {
    bus_offset: u32,
    buffer: [u8; RECEIVE_SIZE + HEADER_SIZE + 64],
    used: usize,
}

impl Decoder {
    pub fn new(bus_offset: u32) -> Self {
        Self {
            bus_offset,
            buffer: [0; RECEIVE_SIZE + HEADER_SIZE + 64],
            used: 0,
        }
    }

    pub fn remaining(&self) -> &[u8] {
        &self.buffer[..self.used]
    }

    pub fn push(&mut self, bytes: &[u8], frames: &mut Vec<Frame>) -> Result<bool, ReceiveCapacity> {
        if bytes.len() > RECEIVE_SIZE || bytes.len() > self.buffer.len() - self.used {
            return Err(ReceiveCapacity);
        }
        self.buffer[self.used..self.used + bytes.len()].copy_from_slice(bytes);
        self.used += bytes.len();
        let mut position = 0;
        while self.used - position >= HEADER_SIZE {
            let length = DLC_LENGTHS[usize::from(self.buffer[position] >> 4)];
            let end = position + HEADER_SIZE + length;
            if end > self.used {
                break;
            }
            if length > 64 {
                self.used = 0;
                return Ok(false);
            }
            if checksum(&self.buffer[position..end]) != 0 {
                self.used = 0;
                return Ok(false);
            }
            let flags = u32::from_le_bytes([
                self.buffer[position + 1],
                self.buffer[position + 2],
                self.buffer[position + 3],
                self.buffer[position + 4],
            ]);
            let bus = u32::from((self.buffer[position] >> 1) & 7);
            let mut source = u64::from(bus.wrapping_add(self.bus_offset));
            if flags & 1 != 0 {
                source += 0xc0;
            }
            if flags & 2 != 0 {
                source += 0x80;
            }
            let mut data = [0u8; 64];
            data[..length].copy_from_slice(&self.buffer[position + HEADER_SIZE..end]);
            frames.push(Frame {
                address: flags >> 3,
                src: source,
                data,
                len: length as u8,
            });
            position = end;
        }
        self.buffer.copy_within(position..self.used, 0);
        self.used -= position;
        Ok(true)
    }
}

pub fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, byte| sum ^ byte)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn encode(address: u32, payload: &[u8]) -> Vec<u8> {
        let mut encoder = Encoder::new(0);
        let mut bytes = Vec::new();
        let mut write = |part: &[u8]| {
            bytes.extend_from_slice(part);
            Ok::<(), ()>(())
        };
        encoder.push(address, 0, payload, &mut write).unwrap();
        encoder.finish(&mut write).unwrap();
        bytes
    }

    #[test]
    fn frames_keep_the_payload_inline_for_can_and_can_fd() {
        for length in DLC_LENGTHS {
            let payload: Vec<u8> = (0..length).map(|i| (i * 7 + 3) as u8).collect();
            let bytes = encode(0x123, &payload);
            let mut decoder = Decoder::new(0);
            let mut frames = Vec::new();
            assert!(decoder.push(&bytes, &mut frames).unwrap());
            assert_eq!(frames.len(), 1);
            let frame = &frames[0];
            assert_eq!(frame.address, 0x123);
            assert_eq!(frame.len as usize, length);
            assert_eq!(frame.payload(), payload.as_slice());
            assert!(frame.data[length..].iter().all(|b| *b == 0));
            assert_eq!(decoder.remaining().len(), 0);
        }
    }

    #[test]
    fn partial_headers_and_payloads_are_retained_across_reads() {
        let payload = [0xA5u8; 64];
        let bytes = encode(0x1F00, &payload);
        let mut decoder = Decoder::new(0);
        let mut frames = Vec::new();
        // One byte per USB read: a header arrives in pieces first.
        for (i, byte) in bytes.iter().enumerate() {
            assert!(decoder.push(&[*byte], &mut frames).unwrap());
            if i + 1 < HEADER_SIZE + 64 {
                assert!(frames.is_empty(), "frame before complete at {i}");
            }
        }
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0].payload(), &payload);
        assert_eq!(frames[0].address, 0x1F00);
        assert_eq!(frames[0].src, 0);
        assert_eq!(decoder.remaining().len(), 0);
    }

    #[test]
    fn serialized_frame_carries_only_the_valid_payload() {
        let frame = Frame {
            address: 7,
            src: 1,
            data: {
                let mut data = [0u8; 64];
                data[..3].copy_from_slice(&[1, 2, 3]);
                data
            },
            len: 3,
        };
        let value = serde_json::to_value(&frame).unwrap();
        assert_eq!(value["data"], serde_json::json!([1, 2, 3]));
    }
}
