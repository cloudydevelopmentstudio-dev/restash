// K-way merge over sorted sources. Sources are ordered newest first: for equal keys the
// earliest source wins and the others are discarded.

use crate::error::Result;
use crate::format::Entry;
use crate::table::Table;
use std::collections::VecDeque;
use std::sync::Arc;

pub enum Source {
    Memory(VecDeque<Entry>),
    Disk { table: Arc<Table>, next_block: usize, buffer: VecDeque<Entry> },
}

impl Source {
    pub fn disk(table: Arc<Table>, start: &[u8]) -> Source {
        let next_block = table.seek(start);
        Source::Disk { table, next_block, buffer: VecDeque::new() }
    }

    // Loads the next block when the buffer runs dry, skipping keys below `start`.
    fn fill(&mut self, start: &[u8]) -> Result<()> {
        if let Source::Disk { table, next_block, buffer } = self {
            while buffer.is_empty() && *next_block < table.blocks() {
                buffer.extend(table.block(*next_block)?.into_iter().filter(|(k, _)| k.as_slice() >= start));
                *next_block += 1;
            }
        }
        Ok(())
    }

    fn buffer(&mut self) -> &mut VecDeque<Entry> {
        match self {
            Source::Memory(b) | Source::Disk { buffer: b, .. } => b,
        }
    }
}

pub struct Merge {
    sources: Vec<Source>,
    start: Vec<u8>,
}

impl Merge {
    pub fn new(sources: Vec<Source>, start: Vec<u8>) -> Merge {
        Merge { sources, start }
    }

    fn step(&mut self) -> Result<Option<Entry>> {
        let mut best: Option<(usize, Vec<u8>)> = None;
        for i in 0..self.sources.len() {
            self.sources[i].fill(&self.start)?;
            if let Some((key, _)) = self.sources[i].buffer().front() {
                if best.as_ref().is_none_or(|(_, b)| key < b) {
                    best = Some((i, key.clone()));
                }
            }
        }
        let Some((winner, key)) = best else { return Ok(None) };
        let entry = self.sources[winner].buffer().pop_front();
        for source in &mut self.sources[winner + 1..] {
            if source.buffer().front().is_some_and(|(k, _)| *k == key) {
                source.buffer().pop_front();
            }
        }
        Ok(entry)
    }
}

impl Iterator for Merge {
    type Item = Result<Entry>;

    fn next(&mut self) -> Option<Self::Item> {
        self.step().transpose()
    }
}
