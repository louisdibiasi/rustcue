//! Fits the rows of a split alignment as a pipeline. Row `k + 1` reads the rating curve of row `k`
//! from left to right, so it can start as soon as the first block of that curve exists.

use std::any::Any;
use std::panic::resume_unwind;
use std::sync::{Arc, OnceLock, mpsc};

use crate::alass::{ProgressHandler, RowScratch, SplitFit};
use crate::rating_type::Rating;
use crate::segments::{PushIterator, RatingSegment};
use crate::time_types::TimeDelta;

/// Larger blocks delay the next row, smaller ones cost more synchronization.
const BLOCK_SEGMENTS: usize = 128;

/// How often to look for the next block before the thread goes to sleep.
const SPINS_BEFORE_SLEEP: usize = 2000;

enum Link {
    More(Arc<Block>),
    End,
    /// The thread that computed this row panicked.
    Failed,
}

struct Block {
    segments: Vec<RatingSegment>,
    next: OnceLock<Link>,
}

impl Block {
    fn new(segments: Vec<RatingSegment>) -> Arc<Block> {
        Arc::new(Block {
            segments,
            next: OnceLock::new(),
        })
    }
}

impl Drop for Block {
    /// Frees an unread curve in a loop, because one call per block could overflow the stack.
    fn drop(&mut self) {
        let mut next = self.next.take();
        while let Some(Link::More(block)) = next {
            next = Arc::into_inner(block).and_then(|mut block| block.next.take());
        }
    }
}

/// The panic of a thread whose input row failed. The original panic is reported instead.
struct EarlierRowFailed;

/// Reads the rating curve of a row and waits for the parts that do not exist yet.
#[derive(Clone)]
struct RowReader {
    block: Arc<Block>,
    index: usize,
}

impl Iterator for RowReader {
    type Item = RatingSegment;

    #[inline]
    fn next(&mut self) -> Option<RatingSegment> {
        loop {
            if let Some(&segment) = self.block.segments.get(self.index) {
                self.index += 1;
                return Some(segment);
            }
            for _ in 0..SPINS_BEFORE_SLEEP {
                if self.block.next.get().is_some() {
                    break;
                }
                std::hint::spin_loop();
            }
            let next = match self.block.next.wait() {
                Link::More(block) => Arc::clone(block),
                Link::End => return None,
                Link::Failed => resume_unwind(Box::new(EarlierRowFailed)),
            };
            self.block = next;
            self.index = 0;
        }
    }
}

/// Publishes the rating curve of a row block by block. Dropping it unfinished marks the row as
/// failed, so a panic anywhere before `finish` cannot leave a reader waiting.
struct RowWriter {
    segments: Vec<RatingSegment>,
    /// The last published block, or `None` once the row is complete.
    tail: Option<Arc<Block>>,
}

impl RowWriter {
    fn publish(&mut self, segments: Vec<RatingSegment>) {
        let block = Block::new(segments);
        if let Some(tail) = self.tail.replace(Arc::clone(&block)) {
            let _ = tail.next.set(Link::More(block));
        }
    }
}

impl PushIterator for RowWriter {
    type Item = RatingSegment;
    type Output = ();

    #[inline]
    fn push(&mut self, segment: RatingSegment) {
        self.segments.push(segment);
        if self.segments.len() == BLOCK_SEGMENTS {
            let full = std::mem::replace(&mut self.segments, Vec::with_capacity(BLOCK_SEGMENTS));
            self.publish(full);
        }
    }

    fn finish(mut self) {
        let rest = std::mem::take(&mut self.segments);
        self.publish(rest);
        if let Some(tail) = self.tail.take() {
            let _ = tail.next.set(Link::End);
        }
    }
}

impl Drop for RowWriter {
    fn drop(&mut self) {
        if let Some(tail) = self.tail.take() {
            let _ = tail.next.set(Link::Failed);
        }
    }
}

fn new_row() -> (RowWriter, RowReader) {
    let head = Block::new(Vec::new());
    let writer = RowWriter {
        segments: Vec::new(),
        tail: Some(Arc::clone(&head)),
    };
    (writer, RowReader { block: head, index: 0 })
}

struct RowTask {
    row: usize,
    previous: RowReader,
    ratings: RowWriter,
}

/// Same result as `SplitFit::run`, computed on up to `threads` threads. The progress handler is only
/// called from the calling thread.
pub fn run<F>(fit: &SplitFit<'_, F>, threads: usize, mut progress: impl ProgressHandler) -> (Vec<TimeDelta>, Rating)
where
    F: Fn(TimeDelta, TimeDelta) -> f64 + Copy + Send + Sync,
{
    let rows = fit.rows();
    let threads = threads.clamp(1, rows.max(2) - 1);
    progress.init(rows as i64);

    let (mut first_row, mut last_reader) = new_row();
    fit.first_row(&mut RowScratch::new(fit))
        .into_iter()
        .for_each(|segment| first_row.push(segment));
    first_row.finish();
    progress.inc();

    // A thread owns the writers of all its rows from the start. If it panics, they are all dropped,
    // which fails every row that would otherwise never be computed.
    let mut tasks: Vec<Vec<RowTask>> = (0..threads).map(|_| Vec::new()).collect();
    for row in 1..rows {
        let (ratings, reader) = new_row();
        let previous = std::mem::replace(&mut last_reader, reader);
        tasks[(row - 1) % threads].push(RowTask { row, previous, ratings });
    }

    let mut offset_buffers: Vec<_> = (1..rows).map(|_| None).collect();
    let (sender, finished_rows) = mpsc::channel();
    let panics: Vec<Box<dyn Any + Send>> = std::thread::scope(|scope| {
        let workers: Vec<_> = tasks
            .into_iter()
            .map(|tasks| {
                let sender = sender.clone();
                scope.spawn(move || {
                    let mut scratch = RowScratch::new(fit);
                    for RowTask { row, previous, ratings } in tasks {
                        let ((), offsets) = fit.next_row(row, [previous.clone(), previous], &mut scratch, ratings);
                        // The receiver only disappears if the calling thread panics.
                        let _ = sender.send((row, offsets));
                    }
                })
            })
            .collect();
        drop(sender);
        for (row, offsets) in finished_rows {
            offset_buffers[row - 1] = Some(offsets);
            progress.inc();
        }
        workers.into_iter().filter_map(|worker| worker.join().err()).collect()
    });
    if !panics.is_empty() {
        let mut panics = panics;
        let original = panics.iter().position(|panic| !panic.is::<EarlierRowFailed>());
        resume_unwind(panics.swap_remove(original.unwrap_or(0)));
    }

    let offset_buffers = offset_buffers
        .into_iter()
        .map(|buffer| buffer.expect("every row finished"))
        .collect();
    let result = fit.trace_back(last_reader.collect(), offset_buffers);
    progress.finish();
    result
}

#[cfg(test)]
pub fn drop_unread_row(blocks: usize) {
    let (mut writer, reader) = new_row();
    for _ in 0..blocks {
        writer.publish(Vec::new());
    }
    drop(writer);
    drop(reader);
}
