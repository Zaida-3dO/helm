//! The line of jobs for the translator. One job runs at a time (a local server answers one
//! request at a time), the most wanted first and, among equals, the newest first: what the
//! reader is looking at now matters more than what scrolled past. Nothing starts on its own:
//! every job comes from a message on screen, a click or a phone message.

use std::collections::HashSet;
use std::sync::{Condvar, Mutex};

/// The most jobs that wait; past it the oldest one that is not a selection is dropped.
pub const MAX_WAITING: usize = 30;

/// How wanted a job is, most first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// A selection the reader asked to translate.
    Span,
    /// The reader's own message.
    Own,
    /// A reply on screen.
    Reply,
    /// A message for the phone.
    Phone,
    /// A newer rendering of a message that already has an older one.
    Rerender,
}

/// A job that can take on what an equal job waiting in the line was asked for.
pub trait Job {
    /// Fold the later ask for the same work into this one.
    fn merge(&mut self, later: Self);
}

struct Entry<J> {
    class: Class,
    seq: u64,
    key: String,
    job: J,
}

struct Inner<J> {
    waiting: Vec<Entry<J>>,
    next_seq: u64,
    running: HashSet<String>,
}

pub struct Queue<J> {
    inner: Mutex<Inner<J>>,
    cv: Condvar,
}

/// What putting a job in the line did.
pub enum Pushed<J> {
    /// It waits.
    Queued,
    /// The same work was already waiting; the ask joined it.
    Joined,
    /// It waits, and this older job was dropped to make room.
    Displaced(String, J),
}

impl<J: Job> Default for Queue<J> {
    fn default() -> Self {
        Self::new()
    }
}

impl<J: Job> Queue<J> {
    pub fn new() -> Self {
        Queue {
            inner: Mutex::new(Inner {
                waiting: Vec::new(),
                next_seq: 0,
                running: HashSet::new(),
            }),
            cv: Condvar::new(),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Inner<J>> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn push(&self, class: Class, key: String, job: J) -> Pushed<J> {
        let mut g = self.lock();
        if let Some(e) = g.waiting.iter_mut().find(|e| e.key == key) {
            e.class = e.class.min(class);
            e.job.merge(job);
            return Pushed::Joined;
        }
        let seq = g.next_seq;
        g.next_seq += 1;
        g.waiting.push(Entry {
            class,
            seq,
            key,
            job,
        });
        let mut pushed = Pushed::Queued;
        if g.waiting.len() > MAX_WAITING {
            let drop = g
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, e)| e.class != Class::Span)
                .min_by_key(|(_, e)| e.seq)
                .map(|(i, _)| i);
            if let Some(i) = drop {
                let gone = g.waiting.remove(i);
                pushed = Pushed::Displaced(gone.key, gone.job);
            }
        }
        drop(g);
        self.cv.notify_one();
        pushed
    }

    /// Wait for the next job and take it. It counts as running until [`done`](Self::done).
    pub fn next(&self) -> (String, J) {
        let mut g = self.lock();
        loop {
            let best = g
                .waiting
                .iter()
                .enumerate()
                .min_by_key(|(_, e)| (e.class, std::cmp::Reverse(e.seq)))
                .map(|(i, _)| i);
            if let Some(i) = best {
                let e = g.waiting.remove(i);
                g.running.insert(e.key.clone());
                return (e.key, e.job);
            }
            g = self.cv.wait(g).unwrap_or_else(|p| p.into_inner());
        }
    }

    pub fn done(&self, key: &str) {
        self.lock().running.remove(key);
    }

    /// Whether work with this key waits or runs.
    pub fn has(&self, key: &str) -> bool {
        let g = self.lock();
        g.running.contains(key) || g.waiting.iter().any(|e| e.key == key)
    }

    /// Nothing waits and nothing runs.
    pub fn idle(&self) -> bool {
        let g = self.lock();
        g.waiting.is_empty() && g.running.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Tag(Vec<&'static str>);

    impl Job for Tag {
        fn merge(&mut self, later: Self) {
            self.0.extend(later.0);
        }
    }

    fn put(q: &Queue<Tag>, class: Class, key: &str, tag: &'static str) -> Pushed<Tag> {
        q.push(class, key.into(), Tag(vec![tag]))
    }

    #[test]
    fn the_most_wanted_goes_first_the_newest_among_equals_and_a_full_line_drops_the_oldest() {
        let q = Queue::new();
        put(&q, Class::Phone, "p", "p");
        put(&q, Class::Reply, "r1", "r1");
        put(&q, Class::Reply, "r2", "r2");
        put(&q, Class::Rerender, "x", "x");
        put(&q, Class::Span, "s", "s");
        put(&q, Class::Own, "o", "o");
        let mut order = Vec::new();
        for _ in 0..6 {
            let (k, _) = q.next();
            order.push(k.clone());
            q.done(&k);
        }
        assert_eq!(order, ["s", "o", "r2", "r1", "p", "x"]);
        assert!(q.idle());

        // The same work asked twice waits once, and is as wanted as the most wanted ask.
        assert!(matches!(put(&q, Class::Rerender, "k", "a"), Pushed::Queued));
        assert!(matches!(put(&q, Class::Own, "k", "b"), Pushed::Joined));
        let (k, job) = q.next();
        assert_eq!((k.as_str(), job.0), ("k", vec!["a", "b"]));
        // While it runs, the key is taken; a new ask for it queues again.
        assert!(q.has("k"));
        assert!(matches!(put(&q, Class::Own, "k", "c"), Pushed::Queued));
        q.done("k");

        // A full line drops its oldest job that is not a selection, never a selection.
        let q = Queue::new();
        put(&q, Class::Span, "span", "s");
        for i in 0..MAX_WAITING - 1 {
            put(&q, Class::Reply, &format!("k{i}"), "r");
        }
        assert!(matches!(
            put(&q, Class::Reply, "late", "r"),
            Pushed::Displaced(k, _) if k == "k0"
        ));
        assert!(q.has("span") && q.has("late") && !q.has("k0"));
    }
}
