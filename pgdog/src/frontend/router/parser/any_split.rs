use std::sync::LazyLock;

use pgdog_config::DataType;
use pgdog_postgres_types::{Array, Datum};

use crate::net::messages::bind::{Format, Parameter};

static MIN_KEYS: LazyLock<Option<usize>> = LazyLock::new(|| {
    std::env::var("PGDOG_ANY_SPLIT_MIN")
        .ok()
        .and_then(|value| value.parse().ok())
});

pub(crate) fn min_keys() -> Option<usize> {
    *MIN_KEYS
}

pub(crate) fn element_oid(data: &[u8], format: Format, data_type: DataType) -> Option<i32> {
    match format {
        Format::Binary => data
            .get(8..12)
            .map(|oid| i32::from_be_bytes([oid[0], oid[1], oid[2], oid[3]])),
        Format::Text => match data_type {
            DataType::Bigint => Some(20),
            DataType::Uuid => Some(2950),
            DataType::Varchar => Some(25),
            DataType::Vector => None,
        },
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct AnySplit {
    param: usize,
    shards: Vec<(usize, Parameter)>,
}

impl AnySplit {
    pub(crate) fn new(
        param: usize,
        groups: Vec<Vec<Datum>>,
        element_oid: i32,
        format: Format,
    ) -> Option<Self> {
        let shards = groups
            .into_iter()
            .enumerate()
            .filter(|(_, elements)| !elements.is_empty())
            .map(|(shard, elements)| {
                let data = Array::new(elements, element_oid).encode(format).ok()?;
                Some((
                    shard,
                    Parameter {
                        len: data.len() as i32,
                        data,
                    },
                ))
            })
            .collect::<Option<Vec<_>>>()?;
        Some(Self { param, shards })
    }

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

#[cfg(test)]
mod test {
    use super::*;

    #[test]
    fn test_text_split() {
        let split = AnySplit::new(
            0,
            vec![
                vec![Datum::Bigint(1), Datum::Bigint(3)],
                vec![],
                vec![Datum::Bigint(-4)],
            ],
            20,
            Format::Text,
        )
        .unwrap();
        assert_eq!(&split.parameter(0).unwrap().data[..], b"{1,3}");
        assert!(split.parameter(1).is_none());
        assert_eq!(&split.parameter(2).unwrap().data[..], b"{-4}");
        assert_eq!(split.shards().collect::<Vec<_>>(), vec![0, 2]);
    }

    #[test]
    fn test_binary_round_trip() {
        let source = Array::new(vec![Datum::Bigint(5), Datum::Bigint(6)], 20)
            .encode(Format::Binary)
            .unwrap();
        let oid = element_oid(&source, Format::Binary, DataType::Bigint).unwrap();
        assert_eq!(oid, 20);
        let decoded = Array::decode_typed(&source, Format::Binary, oid).unwrap();
        let split = AnySplit::new(1, vec![decoded.into_elements()], oid, Format::Binary).unwrap();
        assert_eq!(split.param(), 1);
        assert_eq!(split.parameter(0).unwrap().data, source);
    }

    #[test]
    fn test_text_oid_by_data_type() {
        assert_eq!(
            element_oid(b"{a}", Format::Text, DataType::Varchar),
            Some(25)
        );
        assert_eq!(
            element_oid(b"{a}", Format::Text, DataType::Uuid),
            Some(2950)
        );
        assert_eq!(element_oid(b"{a}", Format::Text, DataType::Vector), None);
    }
}
