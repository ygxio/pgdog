use std::sync::LazyLock;

use bytes::{BufMut, BytesMut};

use crate::net::messages::bind::{Format, Parameter};

static MIN_KEYS: LazyLock<Option<usize>> = LazyLock::new(|| {
    std::env::var("PGDOG_ANY_SPLIT_MIN")
        .ok()
        .and_then(|value| value.parse().ok())
});

pub(crate) fn min_keys() -> Option<usize> {
    *MIN_KEYS
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AnySplit {
    param: usize,
    shards: Vec<(usize, Parameter)>,
}

impl AnySplit {
    pub(crate) fn param(&self) -> usize {
        self.param
    }

    pub(crate) fn parameter(&self, shard: usize) -> Option<&Parameter> {
        self.shards
            .iter()
            .find(|(number, _)| *number == shard)
            .map(|(_, parameter)| parameter)
    }

    pub(crate) fn shards(&self) -> impl Iterator<Item = usize> + '_ {
        self.shards.iter().map(|(shard, _)| *shard)
    }
}

pub(crate) enum ArrayKeys {
    Text(Vec<i64>),
    Binary {
        oid: i32,
        width: usize,
        keys: Vec<i64>,
    },
}

impl ArrayKeys {
    pub(crate) fn decode(data: &[u8], format: Format) -> Option<Self> {
        match format {
            Format::Text => Self::decode_text(data),
            Format::Binary => Self::decode_binary(data),
        }
    }

    fn decode_text(data: &[u8]) -> Option<Self> {
        let text = std::str::from_utf8(data).ok()?.trim();
        let inner = text.strip_prefix('{')?.strip_suffix('}')?.trim();
        if inner.is_empty() {
            return None;
        }
        inner
            .split(',')
            .map(|item| item.trim().parse::<i64>().ok())
            .collect::<Option<Vec<_>>>()
            .map(Self::Text)
    }

    fn decode_binary(data: &[u8]) -> Option<Self> {
        let read_i32 = |pos: usize| -> Option<i32> {
            data.get(pos..pos + 4)
                .map(|b| i32::from_be_bytes([b[0], b[1], b[2], b[3]]))
        };
        if read_i32(0)? != 1 || read_i32(4)? != 0 {
            return None;
        }
        let oid = read_i32(8)?;
        let width = match oid {
            20 => 8,
            23 => 4,
            _ => return None,
        };
        let count = usize::try_from(read_i32(12)?).ok()?;
        let mut keys = Vec::with_capacity(count);
        let mut pos = 20;
        for _ in 0..count {
            if usize::try_from(read_i32(pos)?).ok()? != width {
                return None;
            }
            pos += 4;
            let bytes = data.get(pos..pos + width)?;
            let key = match width {
                8 => i64::from_be_bytes(bytes.try_into().ok()?),
                _ => i64::from(i32::from_be_bytes(bytes.try_into().ok()?)),
            };
            keys.push(key);
            pos += width;
        }
        Some(Self::Binary { oid, width, keys })
    }

    pub(crate) fn keys(&self) -> &[i64] {
        match self {
            Self::Text(keys) | Self::Binary { keys, .. } => keys,
        }
    }

    pub(crate) fn split(&self, param: usize, shards: &[usize], count: usize) -> AnySplit {
        let mut groups: Vec<Vec<i64>> = vec![Vec::new(); count];
        for (key, shard) in self.keys().iter().zip(shards) {
            groups[*shard].push(*key);
        }
        let shards = groups
            .into_iter()
            .enumerate()
            .filter(|(_, keys)| !keys.is_empty())
            .map(|(shard, keys)| (shard, self.encode(&keys)))
            .collect();
        AnySplit { param, shards }
    }

    fn encode(&self, keys: &[i64]) -> Parameter {
        let data = match self {
            Self::Text(_) => {
                let mut buf = BytesMut::with_capacity(keys.len() * 12 + 2);
                buf.put_u8(b'{');
                let mut itoa = itoa::Buffer::new();
                for (i, key) in keys.iter().enumerate() {
                    if i > 0 {
                        buf.put_u8(b',');
                    }
                    buf.put_slice(itoa.format(*key).as_bytes());
                }
                buf.put_u8(b'}');
                buf.freeze()
            }
            Self::Binary { oid, width, .. } => {
                let mut buf = BytesMut::with_capacity(20 + keys.len() * (4 + width));
                buf.put_i32(1);
                buf.put_i32(0);
                buf.put_i32(*oid);
                buf.put_i32(keys.len() as i32);
                buf.put_i32(1);
                for key in keys {
                    buf.put_i32(*width as i32);
                    match width {
                        8 => buf.put_i64(*key),
                        _ => buf.put_i32(*key as i32),
                    }
                }
                buf.freeze()
            }
        };
        Parameter {
            len: data.len() as i32,
            data,
        }
    }
}

#[cfg(test)]
mod test {
    use super::*;

    fn binary(keys: &[i64]) -> Vec<u8> {
        let mut buf = BytesMut::new();
        buf.put_i32(1);
        buf.put_i32(0);
        buf.put_i32(20);
        buf.put_i32(keys.len() as i32);
        buf.put_i32(1);
        for key in keys {
            buf.put_i32(8);
            buf.put_i64(*key);
        }
        buf.to_vec()
    }

    #[test]
    fn test_text_round_trip() {
        let keys = ArrayKeys::decode(b"{1, 2,3 ,-4}", Format::Text).unwrap();
        assert_eq!(keys.keys(), &[1, 2, 3, -4]);
        let split = keys.split(0, &[0, 1, 0, 1], 2);
        assert_eq!(&split.parameter(0).unwrap().data[..], b"{1,3}");
        assert_eq!(&split.parameter(1).unwrap().data[..], b"{2,-4}");
    }

    #[test]
    fn test_binary_round_trip() {
        let keys = ArrayKeys::decode(&binary(&[5, 6, 7]), Format::Binary).unwrap();
        assert_eq!(keys.keys(), &[5, 6, 7]);
        let split = keys.split(1, &[2, 2, 0], 3);
        assert_eq!(&split.parameter(2).unwrap().data[..], &binary(&[5, 6])[..]);
        assert_eq!(&split.parameter(0).unwrap().data[..], &binary(&[7])[..]);
        assert!(split.parameter(1).is_none());
        assert_eq!(split.param(), 1);
    }

    #[test]
    fn test_unsupported() {
        assert!(ArrayKeys::decode(b"{1,NULL}", Format::Text).is_none());
        assert!(ArrayKeys::decode(b"{}", Format::Text).is_none());
        assert!(ArrayKeys::decode(b"{\"a\"}", Format::Text).is_none());
    }
}
