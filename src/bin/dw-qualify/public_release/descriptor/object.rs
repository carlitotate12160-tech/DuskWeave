//! Map-only Serde deserializer guard rejecting positional sequences for descriptor records.

use super::{MAX_DESCRIPTOR_BYTES, PublicReleaseDescriptor, ReleaseError, Res};
use serde::de::{self, Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

struct ObjectOnly<'de, D>(D, std::marker::PhantomData<&'de ()>);

impl<'de, D> ObjectOnly<'de, D> {
    fn new(inner: D) -> Self {
        Self(inner, std::marker::PhantomData)
    }
}

struct ObjectOnlyVisitor<V>(V);
struct ObjectOnlyMapAccess<M>(M);
struct ObjectOnlySeqAccess<S>(S);
struct ObjectOnlySeed<S>(S);

impl<'de, T: DeserializeSeed<'de>> DeserializeSeed<'de> for ObjectOnlySeed<T> {
    type Value = T::Value;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        self.0.deserialize(ObjectOnly::new(deserializer))
    }
}

impl<'de, M: MapAccess<'de>> MapAccess<'de> for ObjectOnlyMapAccess<M> {
    type Error = M::Error;

    fn next_key_seed<K: DeserializeSeed<'de>>(
        &mut self,
        seed: K,
    ) -> Result<Option<K::Value>, Self::Error> {
        self.0.next_key_seed(ObjectOnlySeed(seed))
    }

    fn next_value_seed<V: DeserializeSeed<'de>>(
        &mut self,
        seed: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.next_value_seed(ObjectOnlySeed(seed))
    }
}

impl<'de, S: SeqAccess<'de>> SeqAccess<'de> for ObjectOnlySeqAccess<S> {
    type Error = S::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        seed: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.0.next_element_seed(ObjectOnlySeed(seed))
    }
}

impl<'de, V: Visitor<'de>> Visitor<'de> for ObjectOnlyVisitor<V> {
    type Value = V::Value;

    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.expecting(formatter)
    }

    fn visit_bool<E: de::Error>(self, v: bool) -> Result<Self::Value, E> {
        self.0.visit_bool(v)
    }

    fn visit_i64<E: de::Error>(self, v: i64) -> Result<Self::Value, E> {
        self.0.visit_i64(v)
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<Self::Value, E> {
        self.0.visit_u64(v)
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<Self::Value, E> {
        self.0.visit_f64(v)
    }

    fn visit_str<E: de::Error>(self, v: &str) -> Result<Self::Value, E> {
        self.0.visit_str(v)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, seq: A) -> Result<Self::Value, A::Error> {
        self.0.visit_seq(ObjectOnlySeqAccess(seq))
    }

    fn visit_map<A: MapAccess<'de>>(self, map: A) -> Result<Self::Value, A::Error> {
        self.0.visit_map(ObjectOnlyMapAccess(map))
    }
}

impl<'de, D: Deserializer<'de>> Deserializer<'de> for ObjectOnly<'de, D> {
    type Error = D::Error;

    fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_any(ObjectOnlyVisitor(visitor))
    }

    fn deserialize_seq<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_seq(ObjectOnlyVisitor(visitor))
    }

    fn deserialize_map<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
        self.0.deserialize_map(ObjectOnlyVisitor(visitor))
    }

    fn deserialize_struct<V: Visitor<'de>>(
        self,
        _name: &'static str,
        _fields: &'static [&'static str],
        visitor: V,
    ) -> Result<V::Value, Self::Error> {
        self.0.deserialize_map(ObjectOnlyVisitor(visitor))
    }

    serde::forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
        bytes byte_buf option unit unit_struct newtype_struct tuple
        tuple_struct enum identifier ignored_any
    }
}

pub(super) fn parse_descriptor_bytes(raw: &[u8]) -> Res<PublicReleaseDescriptor> {
    if raw.len() > MAX_DESCRIPTOR_BYTES {
        return Err(ReleaseError::refused("descriptor_exceeds_size_limit"));
    }
    let text =
        std::str::from_utf8(raw).map_err(|_| ReleaseError::refused("descriptor_json_malformed"))?;
    let mut de = serde_json::Deserializer::from_str(text);
    let desc = PublicReleaseDescriptor::deserialize(ObjectOnly::new(&mut de))
        .map_err(|_| ReleaseError::refused("descriptor_json_malformed"))?;
    de.end()
        .map_err(|_| ReleaseError::refused("descriptor_json_malformed"))?;
    Ok(desc)
}
