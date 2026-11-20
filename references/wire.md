# Wire protocols

| Link | Use |
|---|---|
| Public HTTP/JSON | `axum` + `serde` (see `http.md`); `sonic-rs` only where measured |
| External RPC | `tonic` + `prost` |
| Internal low-latency IPC | `rkyv`, validated in place, over length-delimited frames |

## rkyv frames

The reader checks the frame once (`bytecheck`) and then reads fields in place: no
allocation and no copy. With the `unaligned` and `little_endian` features the archive has
no alignment requirement and one byte order, so a frame can be read straight out of a
network buffer on any machine. The frame-length cap is enforced by the codec before a
buffer is allocated.

```rust
use bytes::Bytes;
use rkyv::rancor;
use tokio_util::codec::LengthDelimitedCodec;

/// Hard cap on one frame. Larger frames are rejected before any allocation.
pub const MAX_FRAME: usize = 64 * 1024;

/// A tick as it travels between internal services.
#[derive(rkyv::Archive, rkyv::Serialize, rkyv::Deserialize, Debug, Clone, PartialEq, Eq)]
pub struct Tick {
    /// Monotonic sequence number.
    pub seq: u64,
    /// Price in minor units.
    pub price: i64,
    /// Size in lots.
    pub size: u64,
}

/// Length-prefixed framing with the size cap built in. Wrap a socket with
/// `tokio_util::codec::Framed::new(socket, codec())`.
#[must_use]
pub fn codec() -> LengthDelimitedCodec {
    LengthDelimitedCodec::builder().max_frame_length(MAX_FRAME).new_codec()
}

/// Serialises one tick into a frame payload.
pub fn encode(tick: &Tick) -> Result<Bytes, rancor::Error> {
    let archived = rkyv::to_bytes::<rancor::Error>(tick)?;
    Ok(Bytes::copy_from_slice(&archived))
}

/// Validates an untrusted frame, then reads it in place.
pub fn sequence_of(frame: &[u8]) -> Result<u64, rancor::Error> {
    let tick = rkyv::access::<ArchivedTick, rancor::Error>(frame)?;
    Ok(tick.seq.to_native())
}

/// Validates an untrusted frame and copies it into an owned value.
pub fn decode(frame: &[u8]) -> Result<Tick, rancor::Error> {
    let tick = rkyv::access::<ArchivedTick, rancor::Error>(frame)?;
    rkyv::deserialize::<Tick, rancor::Error>(tick)
}
```

Rules:

- Only `access` (checked). `access_unchecked` is `unsafe` and stays out.
- A schema change is a protocol change: add a version byte to the frame and keep the old
  reader until every peer is upgraded. rkyv archives are not self-describing.
- Convert the archived value into a domain type with `TryFrom` like any other input.
  `bytecheck` proves the bytes are a well-formed `Tick`, not that the tick makes sense.
