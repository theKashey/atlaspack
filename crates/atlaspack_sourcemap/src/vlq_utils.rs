// Based on https://github.com/fitzgen/source-map-mappings
use crate::sourcemap_error::{SourceMapError, SourceMapErrorType};

const SHIFT: u32 = 5;
const MASK: u8 = (1 << SHIFT) - 1;
const CONTINUED: u8 = 1 << SHIFT;
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
const INVALID: u8 = 0xff;
const BASE64_DECODE: [u8; 256] = {
  let mut table = [INVALID; 256];
  let mut i = 0;
  while i < 64 {
    table[BASE64[i] as usize] = i as u8;
    i += 1;
  }
  table
};

/// Same output as `vlq::encode`, appended to a byte buffer.
#[inline]
pub fn encode_vlq(value: i64, output: &mut Vec<u8>) {
  let signed = value < 0;
  let mut value = (value.wrapping_abs() as u64) << 1;
  if signed {
    if value == 0 {
      value = (i64::MAX as u64) + 1;
    }
    value |= 1;
  }
  loop {
    let mut digit = value as u8 & MASK;
    value >>= SHIFT;
    if value > 0 {
      digit |= CONTINUED;
    }
    output.push(BASE64[digit as usize]);
    if value == 0 {
      break;
    }
  }
}

/// Same result and errors as `vlq::decode`, reading from `input` at `*pos`.
#[inline]
pub fn decode_vlq(input: &[u8], pos: &mut usize) -> Result<i64, vlq::Error> {
  let mut accum: u64 = 0;
  let mut shift: u32 = 0;

  loop {
    let byte = *input.get(*pos).ok_or(vlq::Error::UnexpectedEof)?;
    *pos += 1;
    let digit = BASE64_DECODE[byte as usize];
    if digit == INVALID {
      return Err(vlq::Error::InvalidBase64(byte));
    }

    let digit_value = ((digit & MASK) as u64)
      .checked_shl(shift)
      .ok_or(vlq::Error::Overflow)?;
    accum = accum.checked_add(digit_value).ok_or(vlq::Error::Overflow)?;
    shift += SHIFT;

    if digit & CONTINUED == 0 {
      break;
    }
  }

  let abs_value = accum / 2;
  if abs_value > (i64::MAX as u64) {
    return Err(vlq::Error::Overflow);
  }

  if (accum & 1) != 0 {
    Ok(-(abs_value as i64))
  } else {
    Ok(abs_value as i64)
  }
}

#[inline]
pub fn read_relative_vlq(
  previous: &mut i64,
  input: &[u8],
  pos: &mut usize,
) -> Result<(), SourceMapError> {
  let decoded = decode_vlq(input, pos)?;
  let (new, overflowed) = (*previous).overflowing_add(decoded);
  if overflowed || new > (u32::MAX as i64) {
    return Err(SourceMapError::new(
      SourceMapErrorType::UnexpectedlyBigNumber,
    ));
  }

  if new < 0 {
    return Err(SourceMapError::new(
      SourceMapErrorType::UnexpectedNegativeNumber,
    ));
  }

  *previous = new;

  Ok(())
}

#[inline]
pub fn is_mapping_separator(byte: u8) -> bool {
  byte == b';' || byte == b','
}

#[cfg(test)]
mod tests {
  use super::*;
  use pretty_assertions::assert_eq;

  fn values() -> Vec<i64> {
    let mut values = vec![i64::MIN, i64::MIN + 1, i64::MAX, i64::MAX - 1];
    for v in -2100..2100 {
      values.push(v);
    }
    for shift in 0..63 {
      let v = 1i64 << shift;
      values.extend([v - 1, v, v + 1, -v - 1, -v, -v + 1]);
    }
    values
  }

  #[test]
  fn encode_matches_vlq_crate() {
    for v in values() {
      let mut expected = Vec::new();
      vlq::encode(v, &mut expected).unwrap();
      let mut actual = Vec::new();
      encode_vlq(v, &mut actual);
      assert_eq!(actual, expected, "value {v}");
    }
  }

  fn crate_decode(input: &[u8]) -> (String, usize) {
    let mut iter = input.iter().cloned();
    let result = vlq::decode(&mut iter);
    (format!("{result:?}"), input.len() - iter.count())
  }

  fn local_decode(input: &[u8]) -> (String, usize) {
    let mut pos = 0;
    let result = decode_vlq(input, &mut pos);
    (format!("{result:?}"), pos)
  }

  #[test]
  fn decode_matches_vlq_crate() {
    let mut inputs: Vec<Vec<u8>> = vec![
      b"".to_vec(),
      b"g".to_vec(),
      b"gg".to_vec(),
      b"A,".to_vec(),
      b"!".to_vec(),
      b"g!".to_vec(),
      b"g;".to_vec(),
      vec![b'g'; 14],
      vec![b'/'; 14],
      [vec![b'/'; 12], vec![b'D']].concat(),
      [vec![b'/'; 13], vec![b'B']].concat(),
      [vec![b'g'; 13], vec![b'B']].concat(),
      [vec![b'g'; 12], vec![b'P']].concat(),
      [vec![b'g'; 12], vec![b'Q']].concat(),
      [vec![b'g'; 12], vec![b'f']].concat(),
      [vec![b'/'; 12], vec![b'f']].concat(),
      vec![0xff],
    ];
    for v in values() {
      let mut encoded = Vec::new();
      vlq::encode(v, &mut encoded).unwrap();
      encoded.extend_from_slice(b",A");
      inputs.push(encoded);
    }
    for input in inputs {
      assert_eq!(local_decode(&input), crate_decode(&input), "{input:?}");
    }
  }
}
