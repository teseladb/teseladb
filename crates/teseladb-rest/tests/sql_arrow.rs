//! The reply of `POST /v1/sql` in the Arrow media type (025 FR-074): asked for by `Accept`, sent in pieces as the
//! batches come, the end marker only after the last, and none after an error halfway, so that a client sees a cut
//! stream and not a short result.

use std::rc::Rc;

use teseladb_columns::array::{Int64Array, RecordBatch};
use teseladb_columns::ipc::{END_OF_STREAM, StreamItem, StreamReader};
use teseladb_columns::schema::{DataType, Field, Schema};
use teseladb_rest::media::{ARROW_STREAM, ArrowReply, wants_arrow};

fn batch(values: Vec<i64>) -> RecordBatch {
    let schema = Rc::new(Schema::new(vec![Field::new("n", DataType::Int64, false)]));
    RecordBatch::try_new(schema, vec![Rc::new(Int64Array::from(values))]).expect("a batch")
}

#[test]
fn the_arrow_reply_is_chosen_by_accept() {
    assert_eq!(ARROW_STREAM, "application/vnd.apache.arrow.stream");
    assert!(wants_arrow(Some("application/vnd.apache.arrow.stream")));
    assert!(wants_arrow(Some("application/json;q=0.5, application/vnd.apache.arrow.stream")));
    assert!(!wants_arrow(Some("application/json, application/vnd.apache.arrow.stream;q=0.5")));
    assert!(!wants_arrow(Some("application/vnd.apache.arrow.stream;q=0")));
    assert!(!wants_arrow(Some("*/*")), "a wildcard keeps the JSON reply");
    assert!(!wants_arrow(None));
}

#[test]
fn the_pieces_of_a_reply_read_as_one_stream_ending_with_its_marker() {
    let first = batch(vec![1, 2]);
    let mut reply = ArrowReply::start(&first.schema()).expect("schema");
    let mut body = reply.take();
    for b in [first.clone(), batch(vec![3])] {
        reply.batch(&b).expect("batch");
        body.extend(reply.take());
    }
    reply.finish();
    let end = reply.take();
    assert_eq!(end, END_OF_STREAM);
    body.extend(end);
    let mut reader = StreamReader::default();
    reader.push(&body);
    let mut rows = 0;
    loop {
        match reader.next_item().expect("valid").expect("whole") {
            StreamItem::Schema(_) => {}
            StreamItem::Batch(b) => rows += b.num_rows(),
            StreamItem::End => break,
        }
    }
    assert_eq!(rows, 3);
}

#[test]
fn an_error_halfway_leaves_the_stream_without_its_marker() {
    let first = batch(vec![1]);
    let mut reply = ArrowReply::start(&first.schema()).expect("schema");
    reply.batch(&first).expect("batch");
    reply.fail();
    let body = reply.take();
    assert!(!body.ends_with(&END_OF_STREAM));
    assert!(reply.batch(&first).is_err(), "nothing goes after a failure");
    reply.finish();
    assert!(reply.take().is_empty(), "nor the end marker");
    let mut reader = StreamReader::default();
    reader.push(&body);
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Schema(_)))));
    assert!(matches!(reader.next_item(), Ok(Some(StreamItem::Batch(_)))));
    assert!(matches!(reader.next_item(), Ok(None)), "the reader waits for an end that never comes");
}
