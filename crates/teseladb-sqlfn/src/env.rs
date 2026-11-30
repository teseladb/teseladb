//! What a statement gives its functions from outside (025 FR-012, FR-040): the instant it started, the seed of its
//! random values and its time zone. Nothing in the functions reads the clock, the system's randomness or the zone
//! of the machine; the node fixes the three for each statement, as it fixes `$$NOW` for an aggregation, and the
//! simulator reproduces a statement by giving it the same three.
//!
//! The instant reaches the functions through the [`ExecutionProps`] of the statement, which the planner reads when
//! it folds `now()`, `current_date` and `current_time` to literals; the zone through the options of the statement;
//! and the seed through the generator each function that draws values holds, made by [`StatementEnv::generator`].

use std::cell::Cell;
use std::rc::Rc;

use teseladb_columns::time::{DateTime, Utc};
use teseladb_sqlplan::common::Result;
use teseladb_sqlplan::common::config::{ConfigOptions, ConfigTimeZone};
use teseladb_sqlplan::expr::ScalarUDF;
use teseladb_sqlplan::expr::execution_props::ExecutionProps;

use crate::scalar::math::random::RandomFunc;
use crate::scalar::string::uuid::UuidFunc;

/// The instant, the seed and the zone of one statement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StatementEnv {
    instant: DateTime<Utc>,
    seed: u64,
    zone: Option<String>,
}

impl StatementEnv {
    /// The environment of a statement that started at `instant`, draws its random values from `seed` and shows
    /// its times in `zone` (a name of the time zone database or an offset such as `+02:00`; `None` is UTC).
    pub fn new(instant: DateTime<Utc>, seed: u64, zone: Option<String>) -> Self {
        Self { instant, seed, zone }
    }

    /// The instant the statement started: what `now()` gives on every row.
    pub fn instant(&self) -> DateTime<Utc> {
        self.instant
    }

    /// The seed of the random values of the statement.
    pub fn seed(&self) -> u64 {
        self.seed
    }

    /// The time zone of the statement, if it is not UTC.
    pub fn zone(&self) -> Option<&str> {
        self.zone.as_deref()
    }

    /// The properties the statement is planned with: its instant and its options.
    pub fn execution_props(&self, config: Rc<ConfigOptions>) -> ExecutionProps {
        let mut props = ExecutionProps::new();
        props.mark_start_execution(self.instant, config);
        props
    }

    /// Sets the time zone of the statement in `config`. A zone that is neither a name of the time zone database
    /// nor an offset is an error.
    pub fn configure(&self, config: &mut ConfigOptions) -> Result<()> {
        config.execution.time_zone =
            self.zone.as_deref().map(str::parse::<ConfigTimeZone>).transpose()?;
        Ok(())
    }

    /// A generator of the statement's random values. Two generators of the same statement draw different values:
    /// the `stream` names the one each function draws from.
    pub fn generator(&self, stream: u64) -> Generator {
        Generator::new(self.seed ^ stream.wrapping_mul(0x9E37_79B9_7F4A_7C15))
    }

    /// The functions whose values come from the seed of the statement, `random()` and `uuid()`, to be registered
    /// for the statement in place of the defaults.
    pub fn seeded_functions(&self) -> Vec<Rc<ScalarUDF>> {
        vec![
            Rc::new(ScalarUDF::new_from_impl(RandomFunc::with_generator(
                self.generator(RANDOM_STREAM),
            ))),
            Rc::new(ScalarUDF::new_from_impl(UuidFunc::with_generator(
                self.generator(UUID_STREAM),
            ))),
        ]
    }
}

/// The stream of `random()`.
const RANDOM_STREAM: u64 = 1;
/// The stream of `uuid()`.
const UUID_STREAM: u64 = 2;

/// A generator of random values from a seed (xoshiro256** seeded by splitmix64): the same seed gives the same
/// values. It is not for secrets; it is what `random()` and `uuid()` draw from.
#[derive(Debug, Clone)]
pub struct Generator {
    state: Cell<[u64; 4]>,
}

impl Generator {
    /// A generator whose values come from `seed`.
    pub fn new(seed: u64) -> Self {
        let mut mix = seed;
        let mut next = || {
            mix = mix.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = mix;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        Self { state: Cell::new([next(), next(), next(), next()]) }
    }

    /// The next 64 random bits.
    pub fn next_u64(&self) -> u64 {
        let mut s = self.state.get();
        let result = s[1].wrapping_mul(5).rotate_left(7).wrapping_mul(9);
        let t = s[1] << 17;
        s[2] ^= s[0];
        s[3] ^= s[1];
        s[1] ^= s[2];
        s[0] ^= s[3];
        s[2] ^= t;
        s[3] = s[3].rotate_left(45);
        self.state.set(s);
        result
    }

    /// A number in `[0, 1)` with 53 random bits.
    pub fn next_f64(&self) -> f64 {
        const SCALE: f64 = 1.0 / (1u64 << 53) as f64;
        (self.next_u64() >> 11) as f64 * SCALE
    }

    /// 128 random bits.
    pub fn next_u128(&self) -> u128 {
        (u128::from(self.next_u64()) << 64) | u128::from(self.next_u64())
    }
}

impl PartialEq for Generator {
    fn eq(&self, other: &Self) -> bool {
        self.state.get() == other.state.get()
    }
}

impl Eq for Generator {}

impl std::hash::Hash for Generator {
    fn hash<H: std::hash::Hasher>(&self, state: &mut H) {
        self.state.get().hash(state);
    }
}
