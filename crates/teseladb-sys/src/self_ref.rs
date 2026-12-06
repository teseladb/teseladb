//! An owner and two values that borrow from it, kept together (026 FR-121): the copy of a `graph` model, the weights
//! its graph reads in place and the model prepared over them. The prepared model lives once per process and the
//! inference threads share it; its weights stay borrowed from the copy's pages, so the three go and come as one value.
//!
//! The owner and the first value live in allocations of their own, which do not move while the [`Chain`] lives; the
//! values are dropped before what they borrow from, the last one first. A value is only handed out under a lifetime
//! the caller cannot name ([`Chain::with`]), so nothing the caller has can be stored in it.

use std::marker::PhantomData;
use std::ptr::NonNull;

/// A type that borrows for a lifetime: `Of<'a>` borrows for `'a`.
pub trait Family: 'static {
    /// The type that borrows for `'a`.
    type Of<'a>;
}

/// An owner `O`, a value of `A` that borrows from it, and a value of `B` that borrows from both.
pub struct Chain<O: 'static, A: Family, B: Family> {
    /// Borrows from `first` and `owner`; dropped first.
    last: Option<B::Of<'static>>,
    /// Borrows from `owner`; a box of its own, dropped second.
    first: NonNull<A::Of<'static>>,
    /// Dropped last.
    owner: NonNull<O>,
    _owns: PhantomData<(Box<O>, Box<A::Of<'static>>)>,
}

impl<O: 'static, A: Family, B: Family> Chain<O, A, B> {
    /// Keeps `owner`, the value `first` makes from it and the value `last` makes from both.
    ///
    /// # Errors
    ///
    /// The error of `first` or of `last`; what was made is dropped, in the order of a [`Chain`].
    pub fn new<E>(
        owner: O,
        first: impl for<'a> FnOnce(&'a O) -> Result<A::Of<'a>, E>,
        last: impl for<'a> FnOnce(&'a O, &'a A::Of<'a>) -> Result<B::Of<'a>, E>,
    ) -> Result<Self, E> {
        let owner = NonNull::from(Box::leak(Box::new(owner)));
        let mut chain = Chain { last: None, first: NonNull::dangling(), owner, _owns: PhantomData };
        // SAFETY: `owner` points to a box this chain owns, which neither moves nor is freed before the chain drops,
        // after the values that borrow from it; it is only read through shared references.
        let o: &'static O = unsafe { chain.owner.as_ref() };
        let a = match first(o) {
            Ok(a) => a,
            Err(e) => {
                // SAFETY: no value borrows from the owner yet; the box is freed once, here, and the chain forgets it.
                drop(unsafe { Box::from_raw(chain.owner.as_ptr()) });
                std::mem::forget(chain);
                return Err(e);
            }
        };
        chain.first = NonNull::from(Box::leak(Box::new(a)));
        // SAFETY: as for the owner: a box of the chain's that outlives the value that borrows from it.
        let a: &'static A::Of<'static> = unsafe { chain.first.as_ref() };
        chain.last = Some(last(o, a)?);
        Ok(chain)
    }

    /// Runs `f` with the owner and the two values, under a lifetime `f` cannot name beyond its call.
    pub fn with<R>(&self, f: impl for<'q> FnOnce(&'q O, &'q A::Of<'q>, &'q B::Of<'q>) -> R) -> R {
        // SAFETY: the three live as long as `self`, which this call borrows; the types differ from the stored ones
        // only in their lifetime, and `f` works for any lifetime, so it cannot keep or store anything that would
        // outlive the chain.
        let (o, a, b) = unsafe {
            let o: &O = self.owner.as_ref();
            let a = &*self.first.as_ptr().cast::<A::Of<'_>>();
            let b = match &self.last {
                Some(b) => &*std::ptr::from_ref(b).cast::<B::Of<'_>>(),
                None => unreachable!("a chain that exists has its last value"),
            };
            (o, a, b)
        };
        f(o, a, b)
    }
}

impl<O: 'static, A: Family, B: Family> Drop for Chain<O, A, B> {
    fn drop(&mut self) {
        self.last = None;
        // SAFETY: each box was made by `new` and is freed once, here, after what borrows from it.
        unsafe {
            drop(Box::from_raw(self.first.as_ptr()));
            drop(Box::from_raw(self.owner.as_ptr()));
        }
    }
}

// SAFETY: the chain owns the three values; sending or sharing it sends or shares them.
unsafe impl<O: Send + 'static, A: Family, B: Family> Send for Chain<O, A, B>
where
    A::Of<'static>: Send,
    B::Of<'static>: Send,
{
}

// SAFETY: as for `Send`, with shared references to the three values.
unsafe impl<O: Sync + 'static, A: Family, B: Family> Sync for Chain<O, A, B>
where
    A::Of<'static>: Sync,
    B::Of<'static>: Sync,
{
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;
    use std::rc::Rc;

    use super::{Chain, Family};

    struct Words;
    impl Family for Words {
        type Of<'a> = Vec<&'a str>;
    }

    struct Longest;
    impl Family for Longest {
        type Of<'a> = (&'a str, usize);
    }

    fn chain(text: &str) -> Result<Chain<String, Words, Longest>, String> {
        Chain::new(
            text.to_owned(),
            |s: &String| Ok(s.split(' ').collect()),
            |_, words: &Vec<&str>| {
                let longest = words.iter().copied().max_by_key(|w| w.len()).ok_or("empty")?;
                Ok((longest, words.len()))
            },
        )
    }

    #[test]
    fn the_values_borrow_from_the_owner_while_the_chain_lives() {
        let c = chain("un gato negro").unwrap();
        // Nothing borrowed leaves the call: the values come out owned.
        let (owner, words, longest) = c.with(|o, a, b| (o.clone(), a.len(), (b.0.to_owned(), b.1)));
        assert_eq!(owner, "un gato negro");
        assert_eq!(words, 3);
        assert_eq!(longest, ("negro".to_owned(), 3));
        // Sent to another thread, it reads the same.
        let moved = std::thread::spawn(move || c.with(|_, a, _| a.join("-"))).join().unwrap();
        assert_eq!(moved, "un-gato-negro");
    }

    #[test]
    fn a_failure_drops_what_was_made() {
        let e = Chain::<String, Words, Longest>::new(
            String::new(),
            |_| Err::<Vec<&str>, _>("no words"),
            |_, _| Ok(("", 0)),
        );
        assert_eq!(e.err(), Some("no words"));
    }

    struct Logged;
    impl Family for Logged {
        type Of<'a> = Rc<RefCell<Vec<&'static str>>>;
    }

    struct Last;
    impl Family for Last {
        type Of<'a> = Noted<'a>;
    }

    struct Noted<'a>(&'a Rc<RefCell<Vec<&'static str>>>);
    impl Drop for Noted<'_> {
        fn drop(&mut self) {
            self.0.borrow_mut().push("last");
        }
    }

    #[test]
    fn the_last_value_drops_before_what_it_borrows() {
        let log = Rc::new(RefCell::new(Vec::new()));
        let shared = Rc::clone(&log);
        let c =
            Chain::<(), Logged, Last>::new((), move |()| Ok::<_, ()>(shared), |_, l| Ok(Noted(l)))
                .unwrap();
        drop(c);
        assert_eq!(*log.borrow(), ["last"]);
        assert_eq!(Rc::strong_count(&log), 1, "the first value went too");
    }
}
