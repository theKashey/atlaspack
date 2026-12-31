// Based on https://github.com/fitzgen/source-map-mappings
use crate::sourcemap_error::{SourceMapError, SourceMapErrorType};

const SHIFT: u32 = 5;
const MASK: u8 = (1 << SHIFT) - 1;
const CONTINUED: u8 = 1 << SHIFT;
const BASE64: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";

/// Same output as `vlq::encode`, appended to a byte buffer. `vlq::encode` makes one
/// `io::Write::write_all` call per base64 digit, which dominates `write_vlq` on large maps.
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

#[inline]
fn decode_vlq(input: &[u8], pos: &mut usize) -> Result<i64, vlq::Error> {
  let mut bytes = input[*pos..].iter().copied();
  let result = vlq::decode(&mut bytes);
  *pos = input.len() - bytes.len();
  result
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
}
