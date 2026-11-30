//! The one place that maps a [`Codec`] to its decoder and encoder.

use std::io::{self, BufReader, Read};

use crate::format::Codec;

/// Read buffer in front of decoders that don't buffer their input themselves.
pub const READ_BUF: usize = 1 << 20;

/// Streaming decoder for `codec`. Single-threaded and cheap to build, so it doubles as
/// the peek decoder used during format detection.
pub fn decoder<'a, R: Read + 'a>(codec: Codec, r: R) -> io::Result<Box<dyn Read + 'a>> {
    Ok(match codec {
        Codec::None => Box::new(r),
        // Multi* decoders read concatenated members (`cat a.gz b.gz`, pbzip2 output).
        Codec::Gz => Box::new(flate2::read::MultiGzDecoder::new(r)),
        Codec::Bz2 => Box::new(bzip2::read::MultiBzDecoder::new(r)),
        Codec::Xz => Box::new(lzma_rust2::XzReader::new(
            BufReader::with_capacity(READ_BUF, r),
            true,
        )),
        Codec::Zst => {
            let mut d = zstd::stream::read::Decoder::new(r)?;
            d.window_log_max(31)?; // open archives made with `zstd --long=31`
            Box::new(d)
        }
    })
}
