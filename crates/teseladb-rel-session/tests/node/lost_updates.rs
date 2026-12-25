//! No update of those that committed is lost, whatever the others were doing with the same row (033 FR-002, FR-004).

use std::cell::RefCell;
use std::rc::Rc;

use crate::statements::Client;

const TABLE: &str = "create table names (id int primary key, version bigint not null); \
                     insert into names values (1, 1)";
const READ: &str = "select version from names where id = 1";
const LEVELS: [&str; 3] = ["read committed", "repeatable read", "serializable"];

/// The only value of an answer of one row.
fn value(answer: &str) -> i64 {
    let line = answer.lines().nth(1).unwrap_or_default();
    line.parse().unwrap_or_else(|_| panic!("{answer}"))
}

/// One that read a row writes it after another one changed it and committed, before what that one left is released.
#[test]
fn a_row_changed_by_who_has_just_committed_is_not_written_over() {
    for level in &LEVELS[1..] {
        let mut a = Client::new();
        assert!(!a.send(TABLE).contains("ERROR"));
        let mut b = a.another();
        for c in [&mut a, &mut b] {
            c.send(&format!("begin isolation level {level}"));
            assert_eq!(value(&c.send(READ)), 1);
        }
        assert_eq!(a.send("update names set version = 2 where id = 1"), "[UPDATE 1]\n");
        a.cluster.keep_posts();
        assert_eq!(a.send("commit"), "[COMMIT]\n");
        let answer = b.send("update names set version = 2 where id = 1");
        assert!(answer.contains("could not serialize access"), "{level}: {answer}");
        assert_eq!(b.send("commit"), "[ROLLBACK]\n");
        a.cluster.let_go();
        assert_eq!(value(&a.send(READ)), 2, "{level}");
    }
}

/// Where a session of the race is.
#[derive(Clone, Copy, PartialEq, Eq)]
enum At {
    Out,
    Read(i64),
    Wrote,
}

struct Racer {
    client: Client,
    at: At,
}

impl Racer {
    /// Its next step: whether it committed a change.
    fn step(&mut self, level: &str) -> bool {
        match self.at {
            At::Out => {
                self.client.send(&format!("begin isolation level {level}"));
                self.at = At::Read(value(&self.client.send(READ)));
                false
            }
            At::Read(version) => {
                let to = match level {
                    "read committed" => "version + 1".to_owned(),
                    _ => (version + 1).to_string(),
                };
                let update = format!("update names set version = {to} where id = 1");
                let answer = self.client.send(&update);
                let refused = answer.contains("could not serialize access");
                assert!(refused || answer == "[UPDATE 1]\n", "{answer}");
                if refused {
                    self.client.send("rollback");
                }
                self.at = if refused { At::Out } else { At::Wrote };
                false
            }
            At::Wrote => {
                self.at = At::Out;
                self.client.send("commit") == "[COMMIT]\n"
            }
        }
    }
}

/// Sessions that add one to a row in any order, with what the ended ones left released late: the row counts the commits.
#[test]
fn the_row_counts_the_commits_of_a_race() {
    const RACERS: usize = 6;
    const STEPS: usize = 400;
    for (seed, level) in (1u64..).zip(LEVELS) {
        let mut main = Client::new();
        assert!(!main.send(TABLE).contains("ERROR"));
        let racer = |_| Rc::new(RefCell::new(Racer { client: main.another(), at: At::Out }));
        let racers: Vec<_> = (0..RACERS).map(racer).collect();
        let commits = Rc::new(RefCell::new(0));
        let mut random = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut dice = |sides: usize| {
            random ^= random << 13;
            random ^= random >> 7;
            random ^= random << 17;
            (random >> 33) as usize % sides
        };
        for _ in 0..STEPS {
            match dice(4) {
                0 => main.cluster.keep_posts(),
                1 => main.cluster.let_go(),
                _ => {}
            }
            let next = &racers[dice(RACERS)];
            let writes = |r: &Rc<RefCell<Racer>>| r.borrow().at == At::Wrote;
            // Whoever would wait for the row finds that who has it commits meanwhile.
            let holder = racers.iter().find(|r| writes(r) && !Rc::ptr_eq(r, next));
            if let (At::Read(_), Some(holder)) = (next.borrow().at, holder) {
                let (holder, commits) = (holder.clone(), commits.clone());
                let level = level.to_owned();
                main.cluster.later(dice(60) as u64, move || {
                    // One that is doing something itself needs nobody to go on.
                    let Ok(mut holder) = holder.try_borrow_mut() else { return };
                    if holder.at == At::Wrote {
                        *commits.borrow_mut() += i64::from(holder.step(&level));
                    }
                });
            }
            let committed = next.borrow_mut().step(level);
            *commits.borrow_mut() += i64::from(committed);
        }
        main.cluster.let_go();
        for r in &racers {
            r.borrow_mut().client.send("rollback");
        }
        assert_eq!(value(&main.send(READ)), 1 + *commits.borrow(), "{level}");
        assert!(*commits.borrow() > 20, "{level}: {}", commits.borrow());
    }
}
