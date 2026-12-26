//! Compact pipe-only representation of clipboard bytes.

use cbx_model::{
    CapturedNativeFormat, ClipboardPayload, ClipboardSensitivity, ClipboardWriteBatch, OsKind,
};
use serde::{Deserialize, Deserializer, Serialize, Serializer};

mod bytes {
    use super::*;

    pub(super) fn serialize<S: Serializer>(value: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        let encoded = zeroize::Zeroizing::new(cbx_model::encode_base64_standard(value));
        serializer.serialize_str(encoded.as_str())
    }

    pub(super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Vec<u8>, D::Error> {
        let encoded = zeroize::Zeroizing::new(String::deserialize(deserializer)?);
        cbx_model::decode_base64_bytes(&encoded)
            .ok_or_else(|| serde::de::Error::custom("invalid clipboard bytes"))
    }
}

#[derive(Serialize, Deserialize)]
struct Image<B> {
    clipboard_png: B,
    width: u32,
    height: u32,
}

#[derive(Serialize)]
struct EncodedBytes<'a>(#[serde(serialize_with = "bytes::serialize")] &'a [u8]);

#[derive(Deserialize)]
struct DecodedBytes(#[serde(deserialize_with = "bytes::deserialize")] Vec<u8>);

#[derive(Serialize)]
#[serde(tag = "encoding", content = "value", rename_all = "snake_case")]
enum PayloadRef<'a> {
    Png(Image<EncodedBytes<'a>>),
    Other(&'a ClipboardPayload),
}

impl<'a> From<&'a ClipboardPayload> for PayloadRef<'a> {
    fn from(payload: &'a ClipboardPayload) -> Self {
        match payload {
            ClipboardPayload::Image {
                png_bytes,
                width,
                height,
            } => Self::Png(Image {
                clipboard_png: EncodedBytes(png_bytes),
                width: *width,
                height: *height,
            }),
            _ => Self::Other(payload),
        }
    }
}

#[derive(Deserialize)]
#[serde(tag = "encoding", content = "value", rename_all = "snake_case")]
enum Payload {
    Png(Image<DecodedBytes>),
    Other(ClipboardPayload),
}

impl From<Payload> for ClipboardPayload {
    fn from(payload: Payload) -> Self {
        match payload {
            Payload::Png(image) => Self::Image {
                png_bytes: image.clipboard_png.0,
                width: image.width,
                height: image.height,
            },
            Payload::Other(payload) => payload,
        }
    }
}

pub(super) mod payload {
    use super::*;

    pub(in super::super) fn serialize<S: Serializer>(
        value: &ClipboardPayload,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        PayloadRef::from(value).serialize(serializer)
    }

    pub(in super::super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ClipboardPayload, D::Error> {
        Payload::deserialize(deserializer).map(Into::into)
    }
}

#[derive(Serialize, Deserialize)]
struct NativeFormat<N, B> {
    os_kind: OsKind,
    format_name: N,
    bytes: B,
}

#[derive(Serialize, Deserialize)]
struct Batch<P, F, S> {
    primary: P,
    native_formats: Vec<F>,
    staged_file_paths: S,
    sensitivity: ClipboardSensitivity,
}

pub(super) mod batch {
    use super::*;

    pub(in super::super) fn serialize<S: Serializer>(
        value: &ClipboardWriteBatch,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        Batch {
            primary: PayloadRef::from(&value.primary),
            native_formats: value
                .native_formats
                .iter()
                .map(|format| NativeFormat {
                    os_kind: format.os_kind,
                    format_name: format.format_name.as_str(),
                    bytes: EncodedBytes(&format.bytes),
                })
                .collect(),
            staged_file_paths: &value.staged_file_paths,
            sensitivity: value.sensitivity,
        }
        .serialize(serializer)
    }

    pub(in super::super) fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<ClipboardWriteBatch, D::Error> {
        let batch = Batch::<Payload, NativeFormat<String, DecodedBytes>, Vec<String>>::deserialize(
            deserializer,
        )?;
        Ok(ClipboardWriteBatch {
            primary: batch.primary.into(),
            native_formats: batch
                .native_formats
                .into_iter()
                .map(|format| CapturedNativeFormat {
                    os_kind: format.os_kind,
                    format_name: format.format_name,
                    bytes: format.bytes.0,
                })
                .collect(),
            staged_file_paths: batch.staged_file_paths,
            sensitivity: batch.sensitivity,
        })
    }
}
