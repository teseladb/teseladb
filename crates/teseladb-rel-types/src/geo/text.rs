//! The text of the types of geometry and their binary format.

use teseladb_rel_core::{Datum, FnCall, FnTable, Session, SqlError, SqlResult, states};

use super::polygon::{PATH_HEADER, POLYGON_HEADER, check_count};
use super::{Circle, Corners, Line, Path, Point, Polygon, Segment, is_zero};
use crate::float::text::parse_f64_prefix;
use crate::float::{extra_digits, format_f64};
use crate::numutils::is_space;
use crate::support::{Ret, bad_syntax, f, get, ok, soft};
use crate::wire::{Message, bad_binary};

/// A cursor over the text of a value.
struct Reader<'a> {
    rest: &'a str,
    type_name: &'static str,
    whole: &'a str,
}

impl<'a> Reader<'a> {
    fn new(whole: &'a str, type_name: &'static str) -> Reader<'a> {
        Reader { rest: whole, type_name, whole }
    }

    #[cold]
    fn bad(&self) -> SqlError {
        bad_syntax(self.type_name, self.whole)
    }

    fn skip_spaces(&mut self) {
        self.rest = self.rest.trim_start_matches(|c| u8::try_from(c).is_ok_and(is_space));
    }

    fn sees(&self, mark: char) -> bool {
        self.rest.starts_with(mark)
    }

    fn eat(&mut self, mark: char) -> bool {
        let rest = self.rest.strip_prefix(mark);
        self.rest = rest.unwrap_or(self.rest);
        rest.is_some()
    }

    fn need(&mut self, mark: char) -> SqlResult<()> {
        if self.eat(mark) { Ok(()) } else { Err(self.bad()) }
    }

    fn end(&self) -> SqlResult<()> {
        if self.rest.is_empty() { Ok(()) } else { Err(self.bad()) }
    }

    fn number(&mut self) -> SqlResult<f64> {
        let (value, rest) = parse_f64_prefix(self.rest, self.type_name, self.whole)?;
        self.rest = rest;
        Ok(value)
    }

    /// `x,y` with or without parentheses.
    fn point(&mut self) -> SqlResult<Point> {
        self.skip_spaces();
        let has_mark = self.eat('(');
        let x = self.number()?;
        self.need(',')?;
        let y = self.number()?;
        if has_mark {
            self.need(')')?;
            self.skip_spaces();
        }
        Ok(Point { x, y })
    }

    /// Whether there is another parenthesis after this one and spaces; the cursor goes to it.
    fn eat_outer(&mut self) -> bool {
        let start = self.rest;
        if self.eat('(') {
            self.skip_spaces();
            if self.sees('(') {
                return true;
            }
        }
        self.rest = start;
        false
    }

    /// Whether the next parenthesis is the last one that opens.
    fn sees_only_open(&self) -> bool {
        self.sees('(') && self.rest.rfind('(') == Some(0)
    }

    /// Some points, and whether they are in brackets, which is only for what can be open.
    fn points(&mut self, count: usize, can_open: bool) -> SqlResult<(Vec<Point>, bool)> {
        self.skip_spaces();
        let is_open = self.sees('[');
        let mut has_mark = is_open;
        if is_open {
            if !can_open {
                return Err(self.bad());
            }
            self.need('[')?;
        } else if self.eat_outer() {
            has_mark = true;
        } else if self.sees_only_open() {
            has_mark = true;
            self.need('(')?;
            self.skip_spaces();
        }
        let mut points = vec![];
        for _ in 0..count {
            points.push(self.point()?);
            self.eat(',');
        }
        if has_mark {
            if !(self.eat(')') || is_open && self.eat(']')) {
                return Err(self.bad());
            }
            self.skip_spaces();
        }
        Ok((points, is_open))
    }

    /// Two points and nothing else.
    fn two(&mut self, can_open: bool) -> SqlResult<(Point, Point)> {
        let (points, _) = self.points(2, can_open)?;
        self.end()?;
        Ok((points[0], points[1]))
    }

    /// How many points there are by the commas.
    fn count(&self, header: usize) -> SqlResult<usize> {
        let commas = self.whole.bytes().filter(|b| *b == b',').count();
        if commas % 2 == 0 {
            return Err(self.bad());
        }
        check_count(commas.div_ceil(2), header)?;
        Ok(commas.div_ceil(2))
    }
}

fn parse_point(text: &str) -> SqlResult<Point> {
    let mut r = Reader::new(text, "point");
    let point = r.point()?;
    r.end()?;
    Ok(point)
}

fn parse_box(text: &str) -> SqlResult<Corners> {
    let (a, b) = Reader::new(text, "box").two(false)?;
    Ok(ordered(a, b))
}

/// A box with its corners put in order.
fn ordered(mut high: Point, mut low: Point) -> Corners {
    let is_less = |a, b| crate::float::compare_f64(a, b).is_lt();
    if is_less(high.x, low.x) {
        std::mem::swap(&mut high.x, &mut low.x);
    }
    if is_less(high.y, low.y) {
        std::mem::swap(&mut high.y, &mut low.y);
    }
    Corners { high, low }
}

fn parse_segment(text: &str) -> SqlResult<Segment> {
    let (a, b) = Reader::new(text, "lseg").two(true)?;
    Ok(Segment(a, b))
}

fn bad_line(message: &'static str) -> SqlError {
    SqlError::new(states::INVALID_TEXT_REPRESENTATION, message)
}

const NO_SLOPE: &str = "invalid line specification: A and B cannot both be zero";
/// The error of a line of a point.
pub const ONE_POINT: &str = "invalid line specification: must be two distinct points";

fn parse_line(text: &str) -> SqlResult<Line> {
    let mut r = Reader::new(text, "line");
    r.skip_spaces();
    if !r.eat('{') {
        let (a, b) = r.two(true)?;
        if a.is_same(b) {
            return Err(bad_line(ONE_POINT));
        }
        return Line::new(a, a.slope(b)?);
    }
    let a = r.number()?;
    r.need(',')?;
    let b = r.number()?;
    r.need(',')?;
    let c = r.number()?;
    r.need('}')?;
    r.skip_spaces();
    r.end()?;
    if is_zero(a) && is_zero(b) {
        return Err(bad_line(NO_SLOPE));
    }
    Ok(Line { a, b, c })
}

fn parse_path(text: &str) -> SqlResult<Path> {
    let mut r = Reader::new(text, "path");
    let count = r.count(PATH_HEADER)?;
    r.skip_spaces();
    let has_outer = r.sees_only_open();
    if has_outer {
        r.need('(')?;
    }
    let (points, is_open) = r.points(count, true)?;
    if has_outer {
        r.need(')')?;
        r.skip_spaces();
    }
    r.end()?;
    Ok(Path { is_closed: !is_open, points })
}

fn parse_polygon(text: &str) -> SqlResult<Polygon> {
    let mut r = Reader::new(text, "polygon");
    let count = r.count(POLYGON_HEADER)?;
    let (points, _) = r.points(count, false)?;
    r.end()?;
    Ok(Polygon::new(points))
}

fn parse_circle(text: &str) -> SqlResult<Circle> {
    let mut r = Reader::new(text, "circle");
    r.skip_spaces();
    let has_angle = r.eat('<');
    let has_mark = has_angle || r.eat_outer();
    let center = r.point()?;
    r.eat(',');
    let radius = r.number()?;
    if radius < 0.0 {
        return Err(r.bad());
    }
    if has_mark {
        if !(r.eat(')') || r.eat('>')) {
            return Err(r.bad());
        }
        r.skip_spaces();
    }
    r.end()?;
    Ok(Circle { center, radius })
}

/// What writes the numbers of a session.
struct Writer {
    extra: i64,
    out: String,
}

impl Writer {
    fn number(&mut self, value: f64) {
        self.out += &format_f64(value, self.extra);
    }

    fn point(&mut self, p: Point) {
        self.out.push('(');
        self.number(p.x);
        self.out.push(',');
        self.number(p.y);
        self.out.push(')');
    }

    fn points(&mut self, points: &[Point]) {
        for (n, p) in points.iter().enumerate() {
            if n > 0 {
                self.out.push(',');
            }
            self.point(*p);
        }
    }
}

fn write(s: &Session, body: impl FnOnce(&mut Writer)) -> Ret {
    let mut w = Writer { extra: extra_digits(s), out: String::new() };
    body(&mut w);
    ok(w.out)
}

fn write_marked(s: &Session, (open, close): (char, char), points: &[Point]) -> Ret {
    write(s, |w| {
        w.out.push(open);
        w.points(points);
        w.out.push(close);
    })
}

fn point_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let point = get(c.args, 0)?;
    write(s, |w| w.point(point))
}

fn box_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let Corners { high, low } = get(c.args, 0)?;
    write(s, |w| w.points(&[high, low]))
}

fn segment_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let Segment(a, b) = get(c.args, 0)?;
    write_marked(s, ('[', ']'), &[a, b])
}

fn line_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let Line { a, b, c } = get(c.args, 0)?;
    write(s, |w| {
        w.out.push('{');
        w.number(a);
        w.out.push(',');
        w.number(b);
        w.out.push(',');
        w.number(c);
        w.out.push('}');
    })
}

fn path_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let path: Path = get(c.args, 0)?;
    write_marked(s, if path.is_closed { ('(', ')') } else { ('[', ']') }, &path.points)
}

fn polygon_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    write_marked(s, ('(', ')'), &get::<Polygon>(c.args, 0)?.points)
}

fn circle_out(s: &mut Session, c: &mut FnCall<'_>) -> Ret {
    let Circle { center, radius } = get(c.args, 0)?;
    write(s, |w| {
        w.out.push('<');
        w.point(center);
        w.out.push(',');
        w.number(radius);
        w.out.push('>');
    })
}

fn read_point(m: &mut Message<'_>) -> SqlResult<Point> {
    Ok(Point { x: m.f64()?, y: m.f64()? })
}

fn receive_line(m: &mut Message<'_>) -> SqlResult<Line> {
    let line = Line { a: m.f64()?, b: m.f64()?, c: m.f64()? };
    if is_zero(line.a) && is_zero(line.b) {
        return Err(bad_binary(NO_SLOPE));
    }
    Ok(line)
}

fn receive_circle(m: &mut Message<'_>) -> SqlResult<Circle> {
    let circle = Circle { center: read_point(m)?, radius: m.f64()? };
    if circle.radius < 0.0 {
        return Err(bad_binary("invalid radius in external \"circle\" value"));
    }
    Ok(circle)
}

fn receive_points(m: &mut Message<'_>, name: &str, header: usize) -> SqlResult<Vec<Point>> {
    let count = m.i32()?;
    if count <= 0 || count as usize >= (i32::MAX as usize - header) / 16 {
        return Err(bad_binary(format!("invalid number of points in external \"{name}\" value")));
    }
    // The message says how many there are, and it may not have them.
    (0..count).map(|_| read_point(m)).collect()
}

fn receive_path(m: &mut Message<'_>) -> SqlResult<Path> {
    let is_closed = m.u8()? != 0;
    Ok(Path { is_closed, points: receive_points(m, "path", PATH_HEADER)? })
}

fn numbers(numbers: &[f64]) -> Datum {
    Datum::bytes(numbers.iter().flat_map(|n| n.to_be_bytes()).collect::<Vec<u8>>())
}

fn send_points(mut out: Vec<u8>, points: &[Point]) -> Datum {
    out.extend((points.len() as i32).to_be_bytes());
    for p in points {
        out.extend(p.x.to_be_bytes());
        out.extend(p.y.to_be_bytes());
    }
    Datum::bytes(out)
}

pub fn register(table: &mut FnTable) {
    table.add(&[
        ("point_in", soft!(|t: &str| parse_point(t))),
        ("box_in", soft!(|t: &str| parse_box(t))),
        ("lseg_in", soft!(|t: &str| parse_segment(t))),
        ("line_in", soft!(|t: &str| parse_line(t))),
        ("path_in", soft!(|t: &str| parse_path(t))),
        ("poly_in", soft!(|t: &str| parse_polygon(t))),
        ("circle_in", soft!(|t: &str| parse_circle(t))),
        ("point_out", point_out),
        ("box_out", box_out),
        ("lseg_out", segment_out),
        ("line_out", line_out),
        ("path_out", path_out),
        ("poly_out", polygon_out),
        ("circle_out", circle_out),
        ("point_recv", f!(|m: &[u8]| Message::whole(m, read_point)?)),
        (
            "box_recv",
            f!(|m: &[u8]| Message::whole(m, |m| Ok(ordered(read_point(m)?, read_point(m)?)))?),
        ),
        (
            "lseg_recv",
            f!(|m: &[u8]| Message::whole(m, |m| Ok(Segment(read_point(m)?, read_point(m)?)))?),
        ),
        ("line_recv", f!(|m: &[u8]| Message::whole(m, receive_line)?)),
        ("path_recv", f!(|m: &[u8]| Message::whole(m, receive_path)?)),
        (
            "poly_recv",
            f!(|m: &[u8]| {
                let points = Message::whole(m, |m| receive_points(m, "polygon", POLYGON_HEADER));
                Polygon::new(points?)
            }),
        ),
        ("circle_recv", f!(|m: &[u8]| Message::whole(m, receive_circle)?)),
        ("point_send", f!(|p: Point| numbers(&[p.x, p.y]))),
        ("box_send", f!(|b: Corners| numbers(&[b.high.x, b.high.y, b.low.x, b.low.y]))),
        ("lseg_send", f!(|s: Segment| numbers(&[s.0.x, s.0.y, s.1.x, s.1.y]))),
        ("line_send", f!(|l: Line| numbers(&[l.a, l.b, l.c]))),
        ("path_send", f!(|p: Path| send_points(vec![u8::from(p.is_closed)], &p.points))),
        ("poly_send", f!(|p: Polygon| send_points(vec![], &p.points))),
        ("circle_send", f!(|c: Circle| numbers(&[c.center.x, c.center.y, c.radius]))),
    ]);
}
