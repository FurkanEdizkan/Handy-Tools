//! The one place that maps a [`Codec`] to its decoder and encoder.

use std::io::{self, BufReader, Read, Write};
use std::num::NonZeroU64;

use gzp::ZWriter;

use crate::format::Codec;

/// Read buffer in front of decoders that don't buffer their input themselves.
pub const READ_BUF: usize = 1 << 20;

/// Worker threads for the parallel codecs.
pub fn threads() -> u32 {
    std::thread::available_parallelism().map_or(1, |n| n.get() as u32)
}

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

/// Compressing writer. gzip, xz and zstd use every core; bzip2 is single-threaded.
pub enum Encoder<W: Write + Send + 'static> {
    Plain(W),
    Gz(gzp::par::compress::ParCompress<'static, gzp::deflate::Gzip, W>),
    Bz2(bzip2::write::BzEncoder<W>),
    Xz(Box<lzma_rust2::XzWriterMt<W>>),
    Zst(zstd::stream::write::Encoder<'static, W>),
}

impl<W: Write + Send + 'static> Encoder<W> {
    /// `level` is handy's 1–9 scale (`None` = each codec's usual default).
    pub fn new(codec: Codec, w: W, level: Option<u32>) -> io::Result<Self> {
        let n = threads();
        Ok(match codec {
            Codec::None => Encoder::Plain(w),
            // ponytail: pure-Rust gzp can't prime each block with the previous block's
            // dictionary (that needs gzp's C-zlib `any_zlib`), so .gz output runs a few
            // percent larger than pigz. Prefer tar.zst when size matters.
            Codec::Gz => Encoder::Gz(
                gzp::par::compress::ParCompressBuilder::<gzp::deflate::Gzip>::new()
                    .compression_level(gzp::Compression::new(level.unwrap_or(6)))
                    .num_threads(n as usize)
                    .map_err(io::Error::other)?
                    .from_writer(w),
            ),
            Codec::Bz2 => Encoder::Bz2(bzip2::write::BzEncoder::new(
                w,
                bzip2::Compression::new(level.unwrap_or(9)),
            )),
            Codec::Xz => {
                let mut opts = lzma_rust2::XzOptions::with_preset(level.unwrap_or(6));
                // Blocks of 3× the dictionary, like `xz -T0`: big enough to keep the
                // ratio, small enough to spread across cores.
                let block = u64::from(opts.lzma_options.dict_size) * 3;
                opts.set_block_size(NonZeroU64::new(block));
                Encoder::Xz(Box::new(lzma_rust2::XzWriterMt::new(w, opts, n)?))
            }
            Codec::Zst => {
                let mut e = zstd::stream::write::Encoder::new(w, zstd_level(level))?;
                if n > 1 {
                    e.multithread(n)?;
                }
                Encoder::Zst(e)
            }
        })
    }

    pub fn finish(self) -> io::Result<W> {
        match self {
            Encoder::Plain(w) => Ok(w),
            Encoder::Gz(mut e) => e.finish().map_err(io::Error::other),
            Encoder::Bz2(e) => e.finish(),
            Encoder::Xz(e) => (*e).finish(),
            Encoder::Zst(e) => e.finish(),
        }
    }
}

impl<W: Write + Send + 'static> Write for Encoder<W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        match self {
            Encoder::Plain(w) => w.write(buf),
            Encoder::Gz(e) => e.write(buf),
            Encoder::Bz2(e) => e.write(buf),
            Encoder::Xz(e) => e.write(buf),
            Encoder::Zst(e) => e.write(buf),
        }
    }

    fn flush(&mut self) -> io::Result<()> {
        match self {
            Encoder::Plain(w) => w.flush(),
            Encoder::Gz(e) => e.flush(),
            Encoder::Bz2(e) => e.flush(),
            Encoder::Xz(e) => e.flush(),
            Encoder::Zst(e) => e.flush(),
        }
    }
}

/// handy 1–9 → zstd 1–19. The default (3) is zstd's own and already fast.
fn zstd_level(level: Option<u32>) -> i32 {
    const MAP: [i32; 9] = [1, 2, 3, 5, 7, 9, 12, 15, 19];
    level.map_or(3, |l| MAP[(l.clamp(1, 9) - 1) as usize])
}
