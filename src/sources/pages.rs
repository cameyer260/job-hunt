//! Keep the server's offset separate from the number of usable, distinct rows.
//! A partial traversal must never make a disappeared posting look closed.
use crate::models::RawPosting;
use std::collections::HashSet;

#[derive(Default)]
pub(super) struct Pages {
    pub rows: Vec<RawPosting>,
    pub warnings: Vec<String>,
    pub offset: usize,
    total: Option<usize>,
    unparsed: usize,
    seen: HashSet<String>,
}

impl Pages {
    pub fn seen(&self, row: &RawPosting) -> bool {
        self.seen
            .contains(row.source_id.as_ref().unwrap_or(&row.url))
    }

    /// A fully repeated page signals stalled pagination, not a tie at a boundary.
    pub fn has_overlap(&self, rows: &[RawPosting], raw_count: usize) -> bool {
        let repeated = rows.iter().filter(|r| self.seen(r)).count();
        repeated > 0 && repeated < rows.len() && rows.len() == raw_count
    }

    /// Add only previously unseen records from a window straddling a page boundary.
    /// The extra request must never advance the regular server offset.
    pub fn recover_boundary(
        &self,
        rows: &mut Vec<RawPosting>,
        candidates: Vec<RawPosting>,
    ) -> usize {
        let before = rows.len();
        let mut ids: HashSet<String> = rows
            .iter()
            .map(|r| r.source_id.as_ref().unwrap_or(&r.url).clone())
            .collect();
        rows.extend(candidates.into_iter().filter(|r| {
            !self.seen(r) && ids.insert(r.source_id.as_ref().unwrap_or(&r.url).clone())
        }));
        rows.len() - before
    }

    /// Only page one is authoritative. Workday frequently returns total=0 after it.
    /// Return true when there is still work to do.
    pub fn push(&mut self, jobs: Vec<RawPosting>, raw_count: usize, total: Option<usize>) -> bool {
        if self.offset == 0 {
            self.total = total;
        }
        self.unparsed += raw_count.saturating_sub(jobs.len());
        let before = self.rows.len();
        self.rows.extend(jobs.into_iter().filter(|job| {
            self.seen
                .insert(job.source_id.as_ref().unwrap_or(&job.url).clone())
        }));
        self.offset += raw_count;
        let Some(expected) = self.total else {
            self.interrupted("missing total on first page");
            return false;
        };
        if self.offset >= expected {
            if self.rows.len() != expected {
                let repeated = self.offset.saturating_sub(self.rows.len() + self.unparsed);
                self.interrupted(format!(
                    "reached end, {repeated} duplicate IDs, {} unparsed rows",
                    self.unparsed
                ));
            }
            return false;
        }
        if self.rows.len() == before {
            self.interrupted("empty or repeated page");
            return false;
        }
        true
    }

    pub fn interrupted(&mut self, message: impl std::fmt::Display) {
        let count = self.total.map(|n| format!(" of {n}")).unwrap_or_default();
        self.warnings.push(format!(
            "incomplete after {} distinct jobs{count} (offset {}): {message}",
            self.rows.len(),
            self.offset
        ));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn jobs(start: usize, count: usize) -> Vec<RawPosting> {
        (start..start + count)
            .map(|i| RawPosting {
                source_id: Some(i.to_string()),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn follows_fifty_full_pages_then_remainder_even_with_later_total_zero() {
        let mut pages = Pages::default();
        for n in 0..50 {
            assert_eq!(pages.offset, n * 20);
            assert!(pages.push(jobs(n * 20, 20), 20, Some(if n == 0 { 1001 } else { 0 })));
        }
        assert!(!pages.push(jobs(1000, 1), 1, Some(0)));
        assert_eq!(pages.rows.len(), 1001);
        assert!(pages.warnings.is_empty());
    }

    #[test]
    fn detects_repeated_empty_missing_and_truncated_pages() {
        for second in [jobs(0, 2), vec![], jobs(1, 2)] {
            let mut pages = Pages::default();
            assert!(pages.push(jobs(0, 2), 2, Some(4)));
            assert!(!pages.push(second.clone(), second.len(), None));
            assert!(!pages.warnings.is_empty());
            assert!((2..=3).contains(&pages.rows.len()));
        }
        let mut pages = Pages::default();
        assert!(!pages.push(jobs(0, 2), 2, None));
        assert!(!pages.warnings.is_empty());
        let mut pages = Pages::default();
        assert!(pages.push(jobs(0, 1), 2, Some(4)));
        assert_eq!(pages.offset, 2);
        assert!(!pages.push(jobs(2, 2), 2, Some(4)));
        assert!(!pages.warnings.is_empty());
    }

    #[test]
    fn shifted_workday_window_recovers_multiple_tied_results() {
        let mut pages = Pages::default();
        assert!(pages.push(jobs(0, 20), 20, Some(43)));
        assert!(!pages.has_overlap(&jobs(0, 20), 20));
        let mut next = jobs(17, 3);
        next.extend(jobs(23, 17));
        assert!(pages.has_overlap(&next, 20));
        assert_eq!(pages.recover_boundary(&mut next, jobs(10, 20)), 3);
        assert!(pages.push(next, 20, Some(0)));
        assert_eq!(pages.offset, 40);
        assert!(!pages.push(jobs(40, 3), 3, Some(0)));
        assert_eq!(pages.rows.len(), 43);
        assert!(pages.warnings.is_empty());
    }

    #[test]
    fn empty_board_and_exact_multiple_are_complete() {
        let mut pages = Pages::default();
        assert!(!pages.push(Vec::new(), 0, Some(0)));
        assert!(pages.warnings.is_empty());
        assert!(pages.push(jobs(0, 100), 100, Some(200)));
        assert!(!pages.push(jobs(100, 100), 100, Some(200)));
        assert!(pages.warnings.is_empty());
    }
}
