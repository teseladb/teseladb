use super::*;

/// Sessions whose statements are words: `take`, `free`, `say`, `rows`, `fail` over one lock.
#[derive(Default)]
struct Words {
    holder: Option<usize>,
    waits: Vec<usize>,
    done: Vec<(usize, Vec<Answer>)>,
    said: Vec<(usize, String)>,
}

impl Sessions for Words {
    fn run(&mut self, session: Option<usize>, sql: &str) -> Vec<Answer> {
        let session = session.unwrap_or(usize::MAX);
        self.send(session, sql);
        self.answers(session, true).expect("it does not wait")
    }

    fn send(&mut self, session: usize, sql: &str) {
        let answers = match sql {
            "take" if self.holder.is_some() => {
                self.waits.push(session);
                return;
            }
            "take" => {
                self.holder = Some(session);
                vec![Answer::Done]
            }
            "free" => {
                self.holder = None;
                if !self.waits.is_empty() {
                    let next = self.waits.remove(0);
                    self.holder = Some(next);
                    self.done.push((next, vec![Answer::Done]));
                }
                vec![Answer::Done]
            }
            "say" => {
                self.said.push((session, "NOTICE:  hello".to_owned()));
                vec![Answer::Done]
            }
            "rows" => {
                let row = |id: &str, name: Option<&str>| {
                    vec![Some(id.to_owned()), name.map(str::to_owned)]
                };
                let rows = vec![row("7", Some("x")), row("42", None)];
                vec![Answer::Rows(vec!["id".to_owned(), "name".to_owned()], rows)]
            }
            _ => vec![Answer::Failed("ERROR".to_owned(), format!("no {sql}"))],
        };
        self.done.push((session, answers));
    }

    fn answers(&mut self, session: usize, _: bool) -> Option<Vec<Answer>> {
        let at = self.done.iter().position(|(s, _)| *s == session)?;
        Some(self.done.remove(at).1)
    }

    fn notices(&mut self, session: usize) -> Vec<String> {
        let (mine, others) =
            std::mem::take(&mut self.said).into_iter().partition(|n| n.0 == session);
        self.said = others;
        let mine: Vec<(usize, String)> = mine;
        mine.into_iter().map(|(_, text)| text).collect()
    }
}

fn told(text: &str) -> Result<String, String> {
    run(&Spec::parse(text)?, &mut Words::default())
}

#[test]
fn a_file_is_read() {
    let text = "# a case
setup { one }
setup {
 two
}
session \"s \"\"1\"
setup { three }
step a { x; }
step b { y }
teardown { four }
session s2
step c { z }
permutation a c(a, b notices 3) b(*)
";
    let spec = Spec::parse(text).unwrap();
    assert_eq!(spec.setups, ["one", "\n two\n"]);
    assert_eq!((spec.teardown.clone(), &*spec.sessions[0].name), (None, "s \"1"));
    let first = &spec.sessions[0];
    assert_eq!((first.setup.as_deref(), first.teardown.as_deref()), (Some("three"), Some("four")));
    let blockers = vec![Blocker::Step((0, 0)), Blocker::Notices((0, 1), 3)];
    let order = [
        Planned { step: (0, 0), blockers: vec![] },
        Planned { step: (1, 0), blockers },
        Planned { step: (0, 1), blockers: vec![Blocker::Once] },
    ];
    assert_eq!(spec.permutations, [order]);
}

#[test]
fn a_wrong_file_says_why() {
    let session = "session s step a { x }";
    let two = format!("{session} session t step b {{ y }}");
    for (text, error) in [
        ("", "syntax error at line 1: a session was expected"),
        ("session s", "syntax error at line 1: a step was expected"),
        ("session s\nstep a x", "syntax error at line 2: a block of statements was expected"),
        ("session s step a { x", "unterminated sql block at line 1"),
        ("session \"s", "unterminated quoted identifier at line 1"),
        ("session ;", "syntax error at line 1: unexpected character \";\""),
        (&format!("{session} step a {{ y }}"), "duplicate step name: a"),
        (&format!("{session} more"), "syntax error at line 1: the end of the file was expected"),
        (
            &format!("{session} permutation"),
            "syntax error at line 1: the name of a step was expected",
        ),
        (&format!("{session} permutation c"), "undefined step \"c\" specified in permutation"),
        (
            &format!("{session} permutation a(a)"),
            "permutation step \"a\" cannot block on its own session",
        ),
        (
            &format!("{two} permutation a(b)"),
            "undefined blocking step \"b\" referenced in permutation step \"a\"",
        ),
        (
            &format!("{two} permutation a(b notices) b"),
            "syntax error at line 1: a number was expected",
        ),
        (&format!("{two} permutation a(b b"), "syntax error at line 1: \")\" was expected"),
    ] {
        assert_eq!(Spec::parse(text), Err(error.to_owned()), "{text}");
    }
}

#[test]
fn without_orders_every_one_is_run() {
    let spec = Spec::parse("session s step a {} step b {} session t step c {}").unwrap();
    let names = |order: &Vec<Planned>| {
        order.iter().map(|p| spec.step(p.step).name.clone()).collect::<String>()
    };
    assert_eq!(spec.orders().iter().map(names).collect::<Vec<_>>(), ["abc", "acb", "cab"]);
}

#[test]
fn a_step_that_waits_is_told_twice() {
    let text = "session s step a { take } step b { free } session t step c { take } step d { free }
permutation a c b d";
    let expected = "Parsed test spec with 2 sessions

starting permutation: a c b d
step a: take
step c: take <waiting ...>
step b: free
step c: <... completed>
step d: free
";
    assert_eq!(told(text).as_deref(), Ok(expected));
}

#[test]
fn the_rows_the_errors_and_the_notices_are_written() {
    let text = "setup { rows } session s step a { rows } step x { other } session t step b { say }
teardown { other }
permutation a(*) b
permutation a(b notices 1) b";
    let rows = "id|name\n--+----\n 7|x   \n42|    \n(2 rows)\n\n";
    let first = format!(
        "unused step name: x
Parsed test spec with 2 sessions

starting permutation: a b
{rows}step a: rows <waiting ...>
t: NOTICE:  hello
step b: say
step a: <... completed>
{rows}teardown of session t failed: ERROR:  no other
"
    );
    let second = format!(
        "
starting permutation: a b
{rows}step a: rows <waiting ...>
t: NOTICE:  hello
step b: say
step a: <... completed>
{rows}teardown of session t failed: ERROR:  no other
"
    );
    assert_eq!(told(text), Ok(first + &second));
}

#[test]
fn steps_that_wait_for_one_another_are_an_error() {
    let text = "session s step a { take } session t step b { take } permutation a b";
    assert!(told(text).unwrap_err().ends_with("these steps wait for one another: b"));
}

#[test]
fn a_setup_that_fails_is_an_error() {
    let text = "session s setup { other } step a { take }";
    assert_eq!(told(text), Err("setup of session s failed: ERROR:  no other\n".to_owned()));
}

#[test]
fn a_column_of_numbers_goes_to_the_right() {
    let column = |values: &[&str]| {
        let rows: Vec<_> = values.iter().map(|v| vec![Some((*v).to_owned())]).collect();
        table(&["long".to_owned()], &rows)
    };
    assert_eq!(column(&["1", "-2.5"]), "long\n----\n   1\n-2.5\n(2 rows)\n\n");
    assert_eq!(column(&["t"]), "long\n----\nt   \n(1 row)\n\n");
    assert_eq!(column(&["e1"]), "long\n----\ne1  \n(1 row)\n\n");
    assert_eq!(column(&[]), "long\n----\n(0 rows)\n\n");
    assert_eq!(table(&[], &[vec![]]), "(1 row)\n\n");
}
