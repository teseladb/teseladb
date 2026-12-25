//! What goes from the boxes of a node to those of another. The workers themselves are tried by `teseladb-rel-node`, with a
//! thread for each one, and by the tests of a running node.

use teseladb_rel_core::Oid;
use teseladb_types::{Decoder, Encoder};

use super::*;
use crate::testing::talker;

fn errand() -> News {
    News::Work(Box::new(Errand {
        number: 1,
        team: vec![Address { node: 1, number: 7 }, Address { node: 2, number: 8 }],
        work: vec![1, 2, 3],
        text: "select 1".to_owned(),
        statement: -5,
        transaction: 6,
        identity: Some("password:ana".to_owned()),
        settings: Vec::new(),
    }))
}

#[test]
fn what_is_left_in_a_box_is_the_same_in_another_node() {
    let all = [
        errand(),
        News::Frame(2, vec![4; 300]),
        News::Read(70_000),
        News::Granted(1, 9),
        News::Stop,
        News::Cancel,
        News::Gone(3),
        News::Ping,
    ];
    for news in all {
        let mut e = Encoder::new();
        news.put(&mut e);
        let bytes = e.finish();
        assert_eq!(News::get(&mut Decoder::new(&bytes)), Ok(news));
        assert!((0..bytes.len()).all(|n| News::get(&mut Decoder::new(&bytes[..n])).is_err()));
    }
    assert!(News::get(&mut Decoder::new(&[0])).is_err());
    let leader = Address { node: 3, number: 4 };
    let terms = Terms { leader, backend: -2, database: Oid(5), user: Oid(10), most: 8 };
    let mut e = Encoder::new();
    terms.put(&mut e);
    assert_eq!(Terms::get(&mut Decoder::new(&e.finish())), Ok(terms));
}

#[test]
fn a_lane_gives_everything_once_and_in_order_whatever_is_lost() {
    // More than a piece, so that it goes in three.
    let big = News::Frame(1, vec![9; (2 << 20) + 5]);
    let sent = [(4, News::Stop), (5, big), (4, News::Gone(2)), (6, News::Ping)];
    let mut lane = Lane::new(10);
    assert_eq!(lane.to_send(), None);
    for (to, news) in &sent {
        lane.push(*to, news, matches!(news, News::Gone(_)).then_some(77));
    }
    let (mut landing, mut came, mut closed) = (Landing::default(), Vec::new(), Vec::new());
    let mut lost = Vec::new();
    while let Some((id, piece, bytes)) = lane.to_send() {
        // The first answer is lost.
        let mut take = || {
            landing.take((id, piece), &bytes, |to, news| {
                came.push((to, news));
                to != 6
            })
        };
        let first = take().unwrap();
        assert_eq!(take().unwrap(), first);
        assert_eq!(lane.to_send().unwrap(), (id, piece, bytes));
        lost.extend(first);
        closed.push(lane.went());
    }
    assert_eq!(came, sent);
    assert_eq!(lost, [6], "nobody has that box");
    assert_eq!(
        closed,
        [vec![], vec![], vec![77]],
        "it is closed when what was told before is there"
    );
}

#[test]
fn a_lane_whose_node_is_gone_starts_again() {
    let mut lane = Lane::new(10);
    let mut landing = Landing::default();
    lane.push(4, &News::Frame(1, vec![9; 2 << 20]), Some(5));
    let old = lane.to_send().unwrap();
    // Half of something came.
    assert_eq!(landing.take((old.0, old.1), &old.2, |_, _| panic!("it is not whole")), Ok(vec![]));
    assert_eq!(lane.clear(), [5]);
    assert_eq!(lane.to_send(), None);
    lane.push(4, &News::Stop, None);
    let new = lane.to_send().unwrap();
    let mut came = Vec::new();
    let mut take = |(id, piece, bytes): &(u64, u64, Vec<u8>)| {
        landing.take((*id, *piece), bytes, |_, news| {
            came.push(news);
            true
        })
    };
    take(&new).unwrap();
    // One that was late.
    take(&old).unwrap();
    assert_eq!(came, [News::Stop]);
    assert!(landing.take((99, 1), &[1, 0, 0, 0, 0, 0, 0, 0, 7], |_, _| true).is_err());
}

#[test]
fn a_worker_has_the_variables_of_the_session_of_the_statement() {
    let mut leader = talker();
    let set = |s: &mut Session, name: &str, value: &str| {
        let (context, source) = (guc::Context::Suset, guc::Source::Session);
        let action = guc::Action::Set;
        guc::set(s, guc::Change { name, value: Some(value), context, source, action }, true)
            .unwrap();
    };
    set(&mut leader.kit.session, "work_mem", "64");
    set(&mut leader.kit.session, "my.own", "x");
    let lent = guc::lend(&mut leader.kit.session);
    let mut e = Encoder::new();
    lent.iter().for_each(|one| one.put(&mut e));
    let bytes = e.finish();
    let mut d = Decoder::new(&bytes);
    let read: Vec<guc::Lent> = lent.iter().map(|_| guc::Lent::get(&mut d).unwrap()).collect();
    assert_eq!(read, lent);

    let mut worker = talker();
    let s = &mut worker.kit.session;
    guc::borrow(s, read).unwrap();
    assert_eq!((s.guc.get("work_mem"), s.guc.get("my.own")), (Some("64"), Some("x")));
    // A function with a value of its own goes back to the one of the session.
    let level = guc::begin_level(s);
    let (context, source) = (guc::Context::Userset, guc::Source::Session);
    let action = guc::Action::Save;
    let own = guc::Change { name: "work_mem", value: Some("128"), context, source, action };
    guc::set(s, own, true).unwrap();
    assert_eq!(s.guc.get("work_mem"), Some("128"));
    guc::end_level(s, true, level).unwrap();
    assert_eq!(s.guc.get("work_mem"), Some("64"));
}
