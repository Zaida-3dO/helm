//! The line of jobs for the translator, taken the most wanted first and, among equals, the newest
//! first: what the reader is looking at now matters more than what scrolled past. Each kind of work
//! has workers of its own: message translations, what a card waits for, the better answers that
//! follow a card's quick ones, lessons, and what can wait for the model as long as it takes. So none
//! of those holds a message or a card up.
//! Nothing starts on its own: every job comes from a message on screen, a click or a phone message.

use std::collections::HashMap;
use std::sync::{Condvar, Mutex};

/// The most jobs that wait; past it the least wanted is dropped (see [`Queue::push`]).
pub const MAX_WAITING: usize = 30;
/// The most better answers that wait. A pointer passing over a text opens one card after another,
/// and only the last few are still worth a model's time.
pub const MAX_BETTER: usize = 3;

/// How wanted a job is, most first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum Class {
    /// A selection the reader asked to translate, quickly.
    Span,
    /// A lesson the reader asked for: the dialog is open and waiting on it.
    Lesson,
    /// A word card's in-sentence answer: someone is looking at it now, so it goes ahead of the
    /// queued message translations.
    Word,
    /// The chat's own model on a card: it takes the place of the quick answer. Two with one key never
    /// run side by side.
    Better,
    /// The reader's own message.
    Own,
    /// A reply on screen.
    Reply,
    /// A message for the phone.
    Phone,
    /// The reader's own Spanish, checked: only the local model can, so it waits for it.
    Check,
    /// A newer rendering of a message that already has an older one.
    Rerender,
    /// The word card's answers prepared behind a finished translation: behind everything else.
    Prep,
}

impl Class {
    /// Work that waits for the local model behind everything else.
    pub fn background(self) -> bool {
        matches!(self, Class::Check | Class::Rerender | Class::Prep)
    }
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
    /// How many jobs with a key are being done: a key may go back in the line before its job ends.
    running: HashMap<String, usize>,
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
                running: HashMap::new(),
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
        if class == Class::Better {
            let better = |e: &Entry<J>| e.class == Class::Better;
            if g.waiting.iter().filter(|e| better(e)).count() > MAX_BETTER {
                if let Some(i) = g.waiting.iter().position(better) {
                    let gone = g.waiting.remove(i);
                    pushed = Pushed::Displaced(gone.key, gone.job);
                }
            }
        }
        // A full line drops the least wanted job, the oldest among equals: a newer rendering of
        // a message that has one first, then a reply, then the reader's own message. Never a
        // selection, a lesson, a phone message or a check of what the reader wrote: nothing on
        // screen would ask for it again.
        if g.waiting.len() > MAX_WAITING {
            let drop = g
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, e)| {
                    !matches!(
                        e.class,
                        Class::Span | Class::Lesson | Class::Phone | Class::Check
                    )
                })
                .max_by_key(|(_, e)| (e.class, std::cmp::Reverse(e.seq)))
                .map(|(i, _)| i);
            if let Some(i) = drop {
                let gone = g.waiting.remove(i);
                pushed = Pushed::Displaced(gone.key, gone.job);
            }
        }
        drop(g);
        // Not every worker takes every job, so all of them look.
        self.cv.notify_all();
        pushed
    }

    /// Wait for the next job this worker takes, the most wanted first, and take it. It counts as
    /// running until [`done`](Self::done).
    pub fn next(&self, takes: fn(Class) -> bool) -> (String, J) {
        let mut g = self.lock();
        loop {
            let best = g
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, e)| takes(e.class))
                .filter(|(_, e)| e.class != Class::Better || !g.running.contains_key(&e.key))
                .min_by_key(|(_, e)| (e.class, std::cmp::Reverse(e.seq)))
                .map(|(i, _)| i);
            if let Some(i) = best {
                let e = g.waiting.remove(i);
                *g.running.entry(e.key.clone()).or_default() += 1;
                return (e.key, e.job);
            }
            g = self.cv.wait(g).unwrap_or_else(|p| p.into_inner());
        }
    }

    /// Whether work with this key is being done now.
    pub fn is_running(&self, key: &str) -> bool {
        self.lock().running.contains_key(key)
    }

    pub fn done(&self, key: &str) {
        let mut g = self.lock();
        if let Some(n) = g.running.get_mut(key) {
            *n -= 1;
            if *n == 0 {
                g.running.remove(key);
            }
        }
        drop(g);
        // One with the same key may have waited for this.
        self.cv.notify_all();
    }

    /// Whether work with this key waits or runs.
    pub fn has(&self, key: &str) -> bool {
        let g = self.lock();
        g.running.contains_key(key) || g.waiting.iter().any(|e| e.key == key)
    }

    /// Whether a message or a card waits, which the model is for first.
    pub fn wanted_waits(&self) -> bool {
        self.lock()
            .waiting
            .iter()
            .any(|e| e.class != Class::Lesson && !e.class.background())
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
            let (k, _) = q.next(|_| true);
            order.push(k.clone());
            q.done(&k);
        }
        assert_eq!(order, ["s", "o", "r2", "r1", "p", "x"]);
        assert!(q.idle());

        // The same work asked twice waits once, and is as wanted as the most wanted ask.
        assert!(matches!(put(&q, Class::Rerender, "k", "a"), Pushed::Queued));
        assert!(matches!(put(&q, Class::Own, "k", "b"), Pushed::Joined));
        let (k, job) = q.next(|_| true);
        assert_eq!((k.as_str(), job.0), ("k", vec!["a", "b"]));
        // While it runs, the key is taken; a new ask for it queues again.
        assert!(q.has("k"));
        assert!(matches!(put(&q, Class::Own, "k", "c"), Pushed::Queued));
        // Taken by another worker before the first is done, it runs until both are.
        assert_eq!(q.next(|_| true).0, "k");
        q.done("k");
        assert!(q.is_running("k"));
        q.done("k");
        assert!(q.idle());

        // The card's worker takes a card job past a more recent message and a lesson, and nothing
        // else.
        put(&q, Class::Word, "w", "w");
        put(&q, Class::Lesson, "l", "l");
        put(&q, Class::Reply, "r", "r");
        assert_eq!(q.next(|c| matches!(c, Class::Span | Class::Word)).0, "w");

        // Better answers: the newest first, one at a time for a card, and only the last few wait.
        let better = |c| c == Class::Better;
        put(&q, Class::Better, "b1", "a");
        assert_eq!(q.next(better).0, "b1");
        put(&q, Class::Better, "b1", "b");
        put(&q, Class::Better, "b2", "c");
        assert_eq!(q.next(better).0, "b2", "b1 is being asked about");
        q.done("b1");
        assert_eq!(q.next(better).0, "b1");
        for k in ["b1", "b2"] {
            q.done(k);
        }
        for k in ["b3", "b4", "b5"] {
            put(&q, Class::Better, k, "x");
        }
        assert!(matches!(put(&q, Class::Better, "b6", "x"), Pushed::Displaced(k, _) if k == "b3"));

        // A full line drops the least wanted job, the oldest among equals: a newer rendering
        // before a reply, a reply before the reader's own, never a selection or a phone message.
        let q = Queue::new();
        put(&q, Class::Span, "span", "s");
        put(&q, Class::Phone, "phone", "p");
        put(&q, Class::Own, "own", "o");
        for i in 0..MAX_WAITING - 4 {
            put(&q, Class::Reply, &format!("k{i}"), "r");
        }
        put(&q, Class::Rerender, "again", "x");
        let gone = |p: Pushed<Tag>| match p {
            Pushed::Displaced(k, _) => k,
            _ => String::new(),
        };
        assert_eq!(gone(put(&q, Class::Reply, "late", "r")), "again");
        assert_eq!(gone(put(&q, Class::Reply, "later", "r")), "k0");
        assert!(q.has("span") && q.has("phone") && q.has("own") && q.has("late"));
    }
}
