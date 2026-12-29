use std::time::Duration;

mod ffmpeg_binary;

#[doc(hidden)]
pub use ffmpeg_binary::MediaProbe;
pub use ffmpeg_binary::VideoDecoderFFmpegBinary as VideoDecoder;
pub use ffmpeg_binary::{MissingToolsError, check_tools};

#[derive(Debug, Default, Clone, Copy)]
pub struct DecodeTimings {
    pub ffprobe: Duration,
    pub ffmpeg_read: Duration,
    pub decode_and_vad: Duration,
    pub ffmpeg_wait: Duration,
}

pub trait AudioReceiver {
    type Output;
    type Error: std::error::Error + Send + Sync + 'static;

    /// Samples are in 8 kHz mono format.
    fn push_samples(&mut self, samples: &[i16]) -> Result<(), Self::Error>;

    fn finish(self) -> Result<Self::Output, Self::Error>;
}

pub struct ChunkedAudioReceiver<R: AudioReceiver> {
    buffer: Vec<i16>,
    filled: usize,
    next: R,
}

impl<R: AudioReceiver> ChunkedAudioReceiver<R> {
    pub fn new(size: usize, next: R) -> ChunkedAudioReceiver<R> {
        ChunkedAudioReceiver {
            buffer: std::vec::from_elem(0, size),
            filled: 0,
            next,
        }
    }
}

impl<R: AudioReceiver> AudioReceiver for ChunkedAudioReceiver<R> {
    type Output = R::Output;
    type Error = R::Error;

    fn push_samples(&mut self, mut samples: &[i16]) -> Result<(), R::Error> {
        let size = self.buffer.len();
        assert!(size > self.filled);

        if self.filled > 0 {
            let take = std::cmp::min(size - self.filled, samples.len());
            self.buffer[self.filled..self.filled + take].copy_from_slice(&samples[..take]);
            samples = &samples[take..];
            self.filled += take;
            if self.filled < size {
                return Ok(());
            }
            self.next.push_samples(self.buffer.as_slice())?;
            self.filled = 0;
        }

        // Pass full frames directly without copying into the staging buffer.
        let mut frames = samples.chunks_exact(size);
        for frame in &mut frames {
            self.next.push_samples(frame)?;
        }

        let remainder = frames.remainder();
        if !remainder.is_empty() {
            self.buffer[..remainder.len()].copy_from_slice(remainder);
            self.filled = remainder.len();
        }

        Ok(())
    }

    fn finish(self) -> Result<R::Output, R::Error> {
        self.next.finish()
    }
}

/// Use this trait if you want more detailed information about the progress of operations.
pub trait ProgressHandler {
    /// Will be called one time before `inc()` is called. `steps` is the
    /// number of times `inc()` will be called.
    ///
    /// The number of steps is around the number of lines in the "incorrect" subtitle.
    /// Be aware that this number can be zero!
    #[allow(unused_variables)]
    fn init(&mut self, steps: i64) {}

    /// We made (small) progress!
    fn inc(&mut self) {}

    /// Will be called after the last `inc()`, when `inc()` was called `steps` times.
    fn finish(&mut self) {}
}
