//! What a range does with the rows of SQL it holds before it gives them (032 FR-008): it leaves out those a filter does not
//! take, gives only some columns, or adds the rows up by groups.
//!
//! The range does not know the types of SQL, only the bytes of each column ([`Kind`]), so whoever asks says how the bytes
//! compare ([`Order`]) and asks only for what they answer: the equality of a text whose collation tells apart any two
//! different ones, not that of a `numeric`. What a row needs and the range does not have, a value kept elsewhere or a column
//! that came after the row, leaves the row undecided: it goes whole, and whoever asked does its part.

mod codec;
#[cfg(test)]
#[cfg_attr(coverage, coverage(off))]
mod tests;

use std::cmp::Ordering;
use std::collections::BTreeMap;

use teseladb_keys::rel::row::{Cell, Kind, RowView, write};
use teseladb_keys::rel::tag;
use teseladb_lsm::columns::typed::{NAME, RowsView};

/// How deep a filter can be.
const MAX_DEPTH: usize = 64;

/// How the values of a column compare.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Order {
    /// Numbers with a sign, of two, four or eight bytes.
    Signed = 0,
    /// Numbers without a sign, of one or four bytes.
    Unsigned = 1,
    /// Floating point: both zeros are equal, and what is not a number is equal to itself and above the rest.
    Float = 2,
    /// Byte by byte, of any length.
    Bytes = 3,
}

impl Order {
    fn is_of(self, kind: Kind) -> bool {
        match self {
            Order::Signed => matches!(kind, Kind::Int2 | Kind::Int4 | Kind::Int8),
            Order::Unsigned => matches!(kind, Kind::Bool | Kind::Char | Kind::Uint4),
            Order::Float => matches!(kind, Kind::Float4 | Kind::Float8),
            Order::Bytes => matches!(kind, Kind::Fixed(_) | Kind::Var),
        }
    }

    /// How two values compare.
    #[must_use]
    pub fn compare(self, a: &[u8], b: &[u8]) -> Ordering {
        match self {
            Order::Signed => signed(a).cmp(&signed(b)),
            Order::Unsigned => unsigned(a).cmp(&unsigned(b)),
            Order::Bytes => a.cmp(b),
            Order::Float => {
                let (a, b) = (float(a), float(b));
                a.partial_cmp(&b).unwrap_or_else(|| a.is_nan().cmp(&b.is_nan()))
            }
        }
    }
}

fn unsigned(bytes: &[u8]) -> u64 {
    bytes.iter().rev().fold(0, |n, b| n << 8 | u64::from(*b))
}

fn signed(bytes: &[u8]) -> i64 {
    let unused = 64 - 8 * bytes.len().clamp(1, 8) as u32;
    (unsigned(bytes) << unused) as i64 >> unused
}

fn float(bytes: &[u8]) -> f64 {
    match bytes.first_chunk::<4>().filter(|_| bytes.len() == 4) {
        Some(four) => f32::from_le_bytes(*four).into(),
        None => f64::from_bits(unsigned(bytes)),
    }
}

/// A comparison.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Test {
    /// `<`
    Less = 0,
    /// `<=`
    LessOrEqual = 1,
    /// `=`
    Equal = 2,
    /// `<>`
    NotEqual = 3,
    /// `>=`
    GreaterOrEqual = 4,
    /// `>`
    Greater = 5,
}

impl Test {
    /// Whether it holds for two values that compare so.
    #[must_use]
    pub fn holds(self, found: Ordering) -> bool {
        match self {
            Test::Less => found.is_lt(),
            Test::LessOrEqual => found.is_le(),
            Test::Equal => found.is_eq(),
            Test::NotEqual => found.is_ne(),
            Test::GreaterOrEqual => found.is_ge(),
            Test::Greater => found.is_gt(),
        }
    }
}

/// The right side of a comparison.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Side {
    /// Another column, of the same kind.
    Column(u16),
    /// A value, as a column of that kind has it.
    Value(Vec<u8>),
}

/// A condition, which can be true, false or null. Columns count from 0.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Filter {
    /// All of them.
    All(Vec<Filter>),
    /// Some of them.
    Any(Vec<Filter>),
    /// The opposite.
    Not(Box<Filter>),
    /// The column is null.
    IsNull(u16),
    /// The column compares so.
    Compare(u16, Order, Test, Side),
}

/// What comes of a condition on a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Truth {
    True,
    False,
    Null,
    /// The range does not have what it needs.
    Undecided,
}

impl Truth {
    fn of(is_true: bool) -> Truth {
        if is_true { Truth::True } else { Truth::False }
    }

    fn not(self) -> Truth {
        match self {
            Truth::True => Truth::False,
            Truth::False => Truth::True,
            other => other,
        }
    }
}

/// The first of these truths that there is among some, or the last one.
fn strongest(all: impl Iterator<Item = Truth>, ranks: [Truth; 4]) -> Truth {
    let rank = |t: Truth| ranks.iter().position(|r| *r == t).unwrap_or(3);
    let mut best = 3;
    for truth in all {
        best = best.min(rank(truth));
        if best == 0 {
            break;
        }
    }
    ranks[best]
}

/// The bytes of a column: `Err` when the range does not have them, `Ok(None)` for a null.
fn bytes<'a>(cells: &[Cell<'a>], column: u16) -> Result<Option<&'a [u8]>, ()> {
    match cells.get(usize::from(column)) {
        Some(Cell::Null) => Ok(None),
        Some(Cell::Fixed(bytes) | Cell::Var(0, bytes)) => Ok(Some(bytes)),
        Some(Cell::Absent | Cell::Var(..)) | None => Err(()),
    }
}

impl Filter {
    fn truth(&self, cells: &[Cell<'_>]) -> Truth {
        use Truth::{False, Null, True, Undecided};
        match self {
            Filter::All(all) => {
                strongest(all.iter().map(|f| f.truth(cells)), [False, Undecided, Null, True])
            }
            Filter::Any(all) => {
                strongest(all.iter().map(|f| f.truth(cells)), [True, Undecided, Null, False])
            }
            Filter::Not(filter) => filter.truth(cells).not(),
            Filter::IsNull(column) => match cells.get(usize::from(*column)) {
                Some(Cell::Absent) | None => Undecided,
                Some(cell) => Truth::of(*cell == Cell::Null),
            },
            Filter::Compare(column, order, test, side) => {
                let right = match side {
                    Side::Column(other) => bytes(cells, *other),
                    Side::Value(value) => Ok(Some(value.as_slice())),
                };
                match (bytes(cells, *column), right) {
                    (Ok(None), _) | (_, Ok(None)) => Null,
                    (Ok(Some(a)), Ok(Some(b))) => Truth::of(test.holds(order.compare(a, b))),
                    _ => Undecided,
                }
            }
        }
    }

    fn check(&self, kinds: &[Kind], depth: usize) -> bool {
        let stored = |c: u16| kinds.get(usize::from(c)).copied().filter(|k| *k != Kind::InKey);
        depth < MAX_DEPTH
            && match self {
                Filter::All(all) | Filter::Any(all) => {
                    all.iter().all(|f| f.check(kinds, depth + 1))
                }
                Filter::Not(filter) => filter.check(kinds, depth + 1),
                Filter::IsNull(column) => stored(*column).is_some(),
                Filter::Compare(column, order, _, side) => stored(*column).is_some_and(|kind| {
                    order.is_of(kind)
                        && match side {
                            Side::Column(other) => stored(*other) == Some(kind),
                            Side::Value(value) => {
                                kind.width().is_none_or(|width| width == value.len())
                            }
                        }
                }),
            }
    }
}

/// What to add up of the rows of a group.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call {
    /// How many there are.
    Rows,
    /// How many are not null in a column.
    Count(u16),
    /// The sum of a column of whole numbers with a sign, and how many there are.
    Sum(u16),
    /// The least of a column.
    Min(u16, Order),
    /// The greatest of a column.
    Max(u16, Order),
}

/// What has been added up.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    /// How many.
    Count(u64),
    /// The sum of how many.
    Sum(i128, u64),
    /// The best value; `None` when all were null.
    Best(Option<Vec<u8>>),
}

impl Call {
    fn check(self, kinds: &[Kind]) -> bool {
        let kind = |c: u16| kinds.get(usize::from(c)).copied().filter(|k| *k != Kind::InKey);
        match self {
            Call::Rows => true,
            Call::Count(column) => kind(column).is_some(),
            Call::Sum(column) => kind(column).is_some_and(|k| Order::Signed.is_of(k)),
            Call::Min(column, order) | Call::Max(column, order) => {
                kind(column).is_some_and(|k| order.is_of(k))
            }
        }
    }

    /// What there is before the first row.
    #[must_use]
    pub fn start(self) -> State {
        match self {
            Call::Rows | Call::Count(_) => State::Count(0),
            Call::Sum(_) => State::Sum(0, 0),
            Call::Min(..) | Call::Max(..) => State::Best(None),
        }
    }

    /// Whether it can be worked out from what the range has of a row.
    fn is_ready(self, cells: &[Cell<'_>]) -> bool {
        match self {
            Call::Rows => true,
            Call::Count(column) => {
                cells.get(usize::from(column)).is_some_and(|cell| *cell != Cell::Absent)
            }
            Call::Sum(column) | Call::Min(column, _) | Call::Max(column, _) => {
                bytes(cells, column).is_ok()
            }
        }
    }

    fn is_better(self, new: &[u8], old: &[u8]) -> bool {
        match self {
            Call::Min(_, order) => order.compare(new, old).is_lt(),
            Call::Max(_, order) => order.compare(new, old).is_gt(),
            Call::Rows | Call::Count(_) | Call::Sum(_) => false,
        }
    }

    /// Adds a row for which it is ready.
    fn add(self, state: &mut State, cells: &[Cell<'_>]) {
        let is_null = |c: u16| cells.get(usize::from(c)) == Some(&Cell::Null);
        match (self, state) {
            (Call::Rows, State::Count(n)) => *n += 1,
            (Call::Count(column), State::Count(n)) => *n += u64::from(!is_null(column)),
            (Call::Sum(column), State::Sum(total, n)) => {
                if let Ok(Some(value)) = bytes(cells, column) {
                    (*total, *n) = (*total + i128::from(signed(value)), *n + 1);
                }
            }
            (Call::Min(column, _) | Call::Max(column, _), State::Best(best)) => {
                if let Ok(Some(value)) = bytes(cells, column)
                    && best.as_ref().is_none_or(|old| self.is_better(value, old))
                {
                    *best = Some(value.to_vec());
                }
            }
            _ => debug_assert!(false, "a state of another call"),
        }
    }

    /// Adds what another part has of the same group. `None` for states that are not of this call.
    #[must_use]
    pub fn merge(self, a: State, b: State) -> Option<State> {
        Some(match (self, a, b) {
            (Call::Rows | Call::Count(_), State::Count(a), State::Count(b)) => State::Count(a + b),
            (Call::Sum(_), State::Sum(a, n), State::Sum(b, m)) => State::Sum(a + b, n + m),
            (Call::Min(..) | Call::Max(..), State::Best(a), State::Best(b)) => {
                State::Best(match (a, b) {
                    (Some(a), Some(b)) => Some(if self.is_better(&b, &a) { b } else { a }),
                    (a, b) => a.or(b),
                })
            }
            _ => return None,
        })
    }
}

/// What to give of the rows the filter takes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Output {
    /// The rows. Those columns that are not among these come as nulls; without a list, all come as they are.
    Rows(Option<Vec<u16>>),
    /// What some calls add up, by the groups whose columns have the same bytes.
    Groups {
        /// The columns of the groups. None is one group, which is there also without rows.
        by: Vec<u16>,
        /// The calls.
        calls: Vec<Call>,
    },
}

/// What a range does with its rows.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Program {
    /// The kinds of the columns of the table.
    pub kinds: Vec<Kind>,
    /// The rows it wants; without a filter, all.
    pub filter: Option<Filter>,
    /// What it gives of them.
    pub output: Output,
}

/// The values of the columns of a group; `None` for a null.
pub type GroupKey = Vec<Option<Vec<u8>>>;

/// What a range gives.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Page {
    /// Rows, each with its key and with the name of its write before its bytes. With [`Output::Groups`] they are those not
    /// decided. A row comes with whether the filter took it: one that does not is for whoever asked to look at.
    pub rows: Vec<(Vec<u8>, Vec<u8>, bool)>,
    /// What each group adds up, one state for each call. Whoever asked puts together those of all the parts.
    pub groups: Vec<(GroupKey, Vec<State>)>,
    /// The key to go on from; `None` at the end.
    pub next: Option<Vec<u8>>,
}

/// How much a page may have.
#[derive(Clone, Copy, Debug)]
pub struct Room {
    /// The rows looked at.
    pub looked: usize,
    /// The bytes of the rows and the groups it gives.
    pub bytes: usize,
}

/// What a range does with a row.
enum Verdict {
    Out,
    In,
    Undecided,
}

/// The work of a program on some rows.
#[derive(Debug)]
pub struct Work<'p> {
    program: &'p Program,
    rows: Vec<(Vec<u8>, Vec<u8>, bool)>,
    groups: BTreeMap<GroupKey, Vec<State>>,
    held: usize,
}

impl Program {
    /// Whether it can be done: its columns are of the table, in the row and of the kinds each thing needs.
    #[must_use]
    pub fn check(&self) -> bool {
        let stored = |c: &u16| self.kinds.get(usize::from(*c)).is_some_and(|k| *k != Kind::InKey);
        let output = match &self.output {
            Output::Rows(columns) => {
                columns.iter().flatten().all(|c| usize::from(*c) < self.kinds.len())
            }
            // Two zeros that are equal have other bytes.
            Output::Groups { by, calls } => {
                let is_float = |c: &u16| {
                    self.kinds.get(usize::from(*c)).is_some_and(|k| Order::Float.is_of(*k))
                };
                by.iter().all(|c| stored(c) && !is_float(c))
                    && calls.iter().all(|c| c.check(&self.kinds))
            }
        };
        output && self.filter.as_ref().is_none_or(|f| f.check(&self.kinds, 0))
    }

    /// Starts its work on some rows.
    #[must_use]
    pub fn start(&self) -> Work<'_> {
        Work { program: self, rows: Vec::new(), groups: BTreeMap::new(), held: 0 }
    }

    /// Whether a row, the name of its write and what it wrote, is of any use: it is not one the filter leaves out.
    #[must_use]
    pub fn wants(&self, value: &[u8]) -> bool {
        let Some((_, row)) = value.split_at_checked(NAME) else { return true };
        if row.first() == Some(&tag::RECORD) {
            return false;
        }
        let mut cells = Vec::with_capacity(self.kinds.len());
        let Some(_) = RowView::open(row).and_then(|v| v.cells(&self.kinds, &mut cells)) else {
            return true;
        };
        !matches!(self.start().verdict(&cells), Verdict::Out)
    }

    /// Does it with rows that come one after the other until there is no more room. The rows are as the range has them:
    /// the name of a write and what it wrote.
    ///
    /// # Errors
    ///
    /// Those of the rows.
    pub fn run<E>(
        &self,
        rows: impl IntoIterator<Item = Result<(Vec<u8>, Vec<u8>), E>>,
        room: Room,
    ) -> Result<Page, E> {
        let mut work = self.start();
        for (looked, row) in rows.into_iter().enumerate() {
            let (key, value) = row?;
            // It always goes on by one at least.
            if looked >= room.looked.max(1) || (looked > 0 && work.held >= room.bytes) {
                return Ok(work.finish(Some(key)));
            }
            work.row(&key, &value);
        }
        Ok(work.finish(None))
    }
}

impl Work<'_> {
    /// The bytes of what it gives so far.
    #[must_use]
    pub fn held(&self) -> usize {
        self.held
    }

    fn verdict(&self, cells: &[Cell<'_>]) -> Verdict {
        let taken = self.program.filter.as_ref().map_or(Truth::True, |f| f.truth(cells));
        match taken {
            Truth::True => Verdict::In,
            Truth::False | Truth::Null => Verdict::Out,
            Truth::Undecided => Verdict::Undecided,
        }
    }

    /// Adds a row up; `false`, and it is not, when the range does not have all it needs of it.
    fn add(&mut self, by: &[u16], calls: &[Call], cells: &[Cell<'_>]) -> bool {
        let group = by.iter().map(|c| Ok(bytes(cells, *c)?.map(<[u8]>::to_vec)));
        let Ok(group) = group.collect::<Result<GroupKey, ()>>() else { return false };
        if !calls.iter().all(|c| c.is_ready(cells)) {
            return false;
        }
        let size = group.iter().flatten().map(Vec::len).sum::<usize>() + 32 * (1 + calls.len());
        let mut is_new = false;
        let states = self.groups.entry(group).or_insert_with(|| {
            is_new = true;
            calls.iter().map(|c| c.start()).collect()
        });
        calls.iter().zip(states).for_each(|(call, state)| call.add(state, cells));
        self.held += if is_new { size } else { 0 };
        true
    }

    fn give(&mut self, key: &[u8], value: Vec<u8>, is_in: bool) {
        self.held += key.len() + value.len();
        self.rows.push((key.to_vec(), value, is_in));
    }

    /// Takes a row, by its key and the name of its write with what it wrote.
    pub fn row(&mut self, key: &[u8], value: &[u8]) {
        let program = self.program;
        let Some((name, row)) = value.split_at_checked(NAME) else {
            // It is not a row: whoever asked says so.
            return self.give(key, value.to_vec(), false);
        };
        // The key of the row changed, and it is where the new one says.
        if row.first() == Some(&tag::RECORD) {
            return;
        }
        let mut cells = Vec::with_capacity(program.kinds.len());
        let view = RowView::open(row).filter(|v| v.cells(&program.kinds, &mut cells).is_some());
        let Some(view) = view else { return self.give(key, value.to_vec(), false) };
        let is_in = match self.verdict(&cells) {
            Verdict::Out => return,
            Verdict::In => true,
            Verdict::Undecided => false,
        };
        match &program.output {
            Output::Groups { by, calls } if is_in && self.add(by, calls, &cells) => {}
            Output::Rows(Some(columns)) if is_in => {
                let some = project(&view, &program.kinds, &cells, columns);
                let value = some.map_or_else(|| value.to_vec(), |row| [name, &row].concat());
                self.give(key, value, true);
            }
            Output::Groups { .. } | Output::Rows(_) => self.give(key, value.to_vec(), is_in),
        }
    }

    /// Takes the rows of a column block, for a program that adds them up; `false`, and nothing is done, for one that gives
    /// rows, whose numbers the block does not have, or when some row is not decided: they are then taken one by one.
    pub fn columns(&mut self, view: &RowsView<'_>) -> bool {
        let Output::Groups { by, calls } = &self.program.output else { return false };
        let Some(columns) = (0..view.columns()).map(|i| view.column(i)).collect::<Option<Vec<_>>>()
        else {
            return false;
        };
        let kinds = &self.program.kinds;
        // A block can be older than the last columns, never newer than whoever asks.
        if columns.len() > kinds.len() || columns.iter().zip(kinds).any(|(c, k)| c.kind != *k) {
            return false;
        }
        let mut other = self.program.start();
        let mut cells = Vec::with_capacity(kinds.len());
        for row in 0..view.rows() {
            cells.clear();
            cells.extend(columns.iter().map(|c| c.cell(row)));
            cells.resize(kinds.len(), Cell::Absent);
            match other.verdict(&cells) {
                Verdict::Out => {}
                Verdict::In if other.add(by, calls, &cells) => {}
                Verdict::In | Verdict::Undecided => return false,
            }
        }
        for (group, states) in other.groups {
            self.merge(calls, group, states);
        }
        true
    }

    fn merge(&mut self, calls: &[Call], group: GroupKey, states: Vec<State>) {
        let size = group.iter().flatten().map(Vec::len).sum::<usize>() + 32 * (1 + calls.len());
        match self.groups.remove(&group) {
            Some(before) => {
                let both = calls.iter().zip(before.into_iter().zip(states));
                let states = both.filter_map(|(c, (a, b))| c.merge(a, b)).collect();
                self.groups.insert(group, states);
            }
            None => {
                self.held += size;
                self.groups.insert(group, states);
            }
        }
    }

    /// What it gives, and where to go on.
    #[must_use]
    pub fn finish(mut self, next: Option<Vec<u8>>) -> Page {
        if let Output::Groups { by, calls } = &self.program.output
            && by.is_empty()
            && self.groups.is_empty()
        {
            self.groups.insert(Vec::new(), calls.iter().map(|c| c.start()).collect());
        }
        Page { rows: self.rows, groups: self.groups.into_iter().collect(), next }
    }
}

/// The bytes of a row with nulls in the columns nobody wants.
fn project(
    view: &RowView<'_>,
    kinds: &[Kind],
    cells: &[Cell<'_>],
    columns: &[u16],
) -> Option<Vec<u8>> {
    let wanted = |i: usize| u16::try_from(i).is_ok_and(|i| columns.contains(&i));
    // Those that came after the row stay out of it.
    let cells: Vec<Cell<'_>> = cells
        .iter()
        .take(view.columns)
        .enumerate()
        .map(|(i, cell)| if wanted(i) || *cell == Cell::Absent { *cell } else { Cell::Null })
        .collect();
    write(view.head, &kinds[..cells.len()], &cells)
}
