"""Writes the cases of the support functions of indexes from the pages and the plans of the reference server.

    python3 tests/index_support.py "psql -h 127.0.0.1 -p 5519 -U ref -d lane030" src/index_support/cases

It needs the extension `pageinspect`. Files, with tabs between the fields and the values as SQL shows them:
  keys.tsv    class, value, the keys the index has of it in hexadecimal
  queries.tsv class, operator, query, how many of the documents of docs.tsv the index gives
  docs.tsv    kind, value
  splits.tsv  class, the values in the order they were added until the page was full, those of each page, the key of each
              page, and for some more values the page they went to
"""
import json
import random
import re
import shlex
import subprocess
import sys

PSQL = shlex.split(sys.argv[1]) + ['-XqAt', '-v', 'ON_ERROR_STOP=1']
OUT = sys.argv[2]
SEP = '\x1f'
rnd = random.Random(30)


def sql(text):
    run = subprocess.run(PSQL + ['-F', SEP, '-f', '-'], input=text, capture_output=True, text=True)
    if run.returncode:
        sys.exit(run.stderr[:2000])
    return [line.split(SEP) for line in run.stdout.split('\n') if line]


def lit(text):
    return "'" + text.replace("'", "''") + "'"


def write(name, rows):
    with open(f'{OUT}/{name}', 'w') as f:
        for row in rows:
            assert not any('\t' in c or '\n' in c for c in row), row
            f.write('\t'.join(row) + '\n')


# Documents.
WORDS = ['a', 'b', 'c', 'foo', 'bar', 'año', 'x y', '', 'T', '1']
LONG = 'long ' * 30


def scalar():
    return rnd.choice([
        lambda: rnd.choice(WORDS), lambda: rnd.choice(WORDS), lambda: LONG + rnd.choice('ab'),
        lambda: rnd.randint(-2, 3), lambda: rnd.choice([1.5, 1.50, 1e5, -0.25, 100, 12345678901234567890]),
        lambda: rnd.choice([True, False, None])])()


def document(depth=0):
    kind = rnd.random()
    if depth > 3 or (depth and kind < .4) or kind < .06:
        return scalar()
    count = rnd.choice([0, 1, 1, 2, 2, 3])
    if kind < .7:
        return {rnd.choice(WORDS): document(depth + 1) for _ in range(count)}
    return [document(depth + 1) for _ in range(count)]


def path(depth=0):
    way = rnd.choice(['$', '$', '@'] if depth else ['$'])
    for _ in range(rnd.randint(0, 3)):
        way += rnd.choice(['."%s"' % rnd.choice(WORDS), '."%s"' % rnd.choice(WORDS), '[*]', '[0]', '.*', '.**', '.size()',
                           '.**{1}'])
        if depth < 2 and rnd.random() < .25:
            way += ' ?(%s)' % predicate(depth + 1)
    return way


def predicate(depth):
    kind = rnd.random()
    if depth < 4 and kind < .3:
        return '(%s) %s (%s)' % (predicate(depth + 1), rnd.choice(['&&', '||']), predicate(depth + 1))
    if depth < 4 and kind < .4:
        return '!(%s)' % predicate(depth + 1)
    if kind < .5:
        return 'exists(%s)' % path(depth)
    value = json.dumps(scalar(), ensure_ascii=False)
    if value.startswith('-'):
        value = '1'
    sides = [path(depth), value]
    if rnd.random() < .2:
        sides.reverse()
    return ' '.join([sides[0], rnd.choice(['==', '==', '==', '==', '!=', '<']), sides[1]])


LEXEMES = [w for w in 'cat dog fish bird catalog doge fishy tree treehouse sky ñandú z'.split()] + ['w%d' % n for n in range(600)]


def vector(most):
    count = rnd.choice([0, 1, 2, 3, 5, 8, 20, most])
    out = []
    for w in sorted(set(rnd.choices(LEXEMES, k=min(count, most)) + rnd.choices(LEXEMES[:12], k=min(3, count)))):
        out.append("'%s'" % w + (':%d%s' % (rnd.randint(1, 50), rnd.choice(['', 'A', 'B'])) if rnd.random() < .7 else ''))
    return ' '.join(out)


def query(depth=0):
    kind = rnd.random()
    if depth > 3 or kind < .4:
        return "'%s'%s" % (rnd.choice(LEXEMES[:12] + LEXEMES[:12] + LEXEMES[:60]), rnd.choice(['', '', '', ':*', ':A', ':AB*']))
    if kind < .5:
        return '!(%s)' % query(depth + 1)
    return '(%s) %s (%s)' % (query(depth + 1), rnd.choice(['&', '|', '<->', '<2>']), query(depth + 1))


def span(kind='', low=-60, high=60):
    """A range of integers, of a kind: `n`ormal, without `l`ower or `u`pper bound, without `b`oth, or `e`mpty."""
    kind = rnd.choice(kind or 'nnnnnnnnnnnnlube')
    a = rnd.randint(low, high)
    b = a + rnd.choice([1, 2, 3, 5, 10, 30])
    return {'n': f'[{a},{b})', 'l': f'(,{b})', 'u': f'[{a},)', 'b': '(,)', 'e': 'empty'}[kind]


def fine_span(kind=''):
    """A range of numbers, whose bounds can be in it or not."""
    out = span(kind)
    if out == 'empty':
        return out
    out = ','.join(b + rnd.choice(['', '.5', '.25']) if b[-1:].isdigit() else b for b in out[1:-1].split(','))
    return ('(' if out[0] == ',' else rnd.choice('[(')) + out + (')' if out[-1] == ',' else rnd.choice(')]'))


def spans():
    return '{' + ','.join(span('nnnnnnnnnnlu', -40, 40) for _ in range(rnd.choice([0, 1, 1, 2, 3]))) + '}'


docs = [json.dumps(document(), ensure_ascii=False) for _ in range(260)]
docs = [r[0] for r in sql(';'.join(f'select {lit(d)}::jsonb' for d in docs) + ';')]
vectors = [r[0] if r else '' for r in sql(';'.join(f"select {lit(vector(170))}::tsvector::text || ''" for _ in range(200)) + ';')]
queries = [r[0] for r in sql(';'.join(f'select {lit(query())}::tsquery' for _ in range(150)) + ';')]
RANGES = {'int4range': span, 'numrange': fine_span, 'int4multirange': spans}
ranges = {kind: [r[0] for r in sql(';'.join(f'select {lit(make())}::{kind}' for _ in range(220)) + ';')]
          for kind, make in RANGES.items()}
write('docs.tsv', [('jsonb', d) for d in docs] + [('tsvector', v) for v in vectors] + [('tsquery', q) for q in queries]
      + [(kind, v) for kind, values in ranges.items() for v in values])

TYPES = {'jsonb_ops': 'jsonb', 'jsonb_path_ops': 'jsonb', 'tsvector_ops': 'tsvector', 'tsquery_ops': 'tsquery'}


# The keys of a value.
def tuples(page):
    """The data of the index tuples of a page."""
    lower = int.from_bytes(page[12:14], 'little')
    for at in range(24, lower, 4):
        pointer = int.from_bytes(page[at:at + 4], 'little')
        start = pointer & 0x7fff
        info = int.from_bytes(page[start + 6:start + 8], 'little')
        # A row without keys has an entry of its own, which is a null.
        yield b'' if info & 0x8000 else page[start + 8:start + (info & 0x1fff)]


def varlena(data):
    if data[0] & 1:
        return data[1:data[0] >> 1]
    return data[4:int.from_bytes(data[:4], 'little') >> 2]


def gist_key(kind, data, shown=''):
    """The key of a tuple. In the reference the flags of a `gtsvector` have four bytes, and here one. A range is shown as
    text, with a star when some range below it is empty."""
    if kind in RANGES:
        text = re.fullmatch(r'\(v\)=\("?(.*?)"?\)', shown)[1]
        return text + ('*' if varlena(data)[-1] & 0x80 else '')
    if kind == 'tsquery':
        return data[:8].hex()
    data = varlena(data)
    return (data[:1] + data[4:]).hex()


def keys(method, cls, values, options=''):
    kind = TYPES[cls]
    block = 1 if method == 'gin' else 0
    more = 'with (fastupdate=off)' if method == 'gin' else ''
    rows = sql(f"""
        drop table if exists k; create table k(v {kind}); create index ki on k using {method}(v {cls}{options}) {more};
        create temp table input(n int, v {kind}); create temp table output(n int, page bytea);
        insert into input values {','.join(f'({n},{lit(v)})' for n, v in enumerate(values))};
        do $$ declare r record; begin
          for r in select * from input order by n loop
            truncate k; insert into k values (r.v); insert into output values (r.n, get_raw_page('ki', {block}));
          end loop; end $$;
        select encode(page, 'hex') from output order by n;""")
    return [list(tuples(bytes.fromhex(r[0]))) for r in rows]


rows = []
for v, found in zip(docs, keys('gin', 'jsonb_ops', docs)):
    rows.append(('jsonb_ops', v, ' '.join(varlena(d).hex() for d in found if d)))
for v, found in zip(docs, keys('gin', 'jsonb_path_ops', docs)):
    rows.append(('jsonb_path_ops', v, ' '.join(d[:4].hex() for d in found if d)))
few = [v for v in vectors if len(v) < 4000][:60]
for v, found in zip(few, keys('gin', 'tsvector_ops', few)):
    rows.append(('gin', v, ' '.join(varlena(d).hex() for d in found if d)))
for length in (1, 20, 124):
    for v, found in zip(vectors, keys('gist', 'tsvector_ops', vectors, f'(siglen={length})')):
        rows.append((f'gist{length}', v, gist_key('tsvector', found[0])))
for v, found in zip(queries, keys('gist', 'tsquery_ops', queries)):
    rows.append(('tsquery', v, gist_key('tsquery', found[0])))
write('keys.tsv', rows)


# How many rows the index gives.
def candidates(method, cls, values, asked, options=''):
    kind = TYPES.get(cls) or next(k for k in RANGES if values is ranges[k])
    head = f"""
        drop table if exists q; create table q(v {kind}); insert into q values {','.join(f'({lit(v)})' for v in values)};
        create index on q using {method}(v {cls}{options}); analyze q; set enable_seqscan=off; set enable_indexscan=off;
        set client_min_messages=error;"""
    text = head
    for op, right, value in asked:
        text += f"explain (analyze, costs off, timing off, summary off, buffers off, format json) select * from q where v {op} {lit(value)}::{right};\nselect '{SEP}';\n"
    run = subprocess.run(PSQL + ['-f', '-'], input=text, capture_output=True, text=True)
    if run.returncode:
        sys.exit(run.stderr[:2000])
    out = []
    for (op, right, value), plan in zip(asked, run.stdout.split(SEP)):
        node = json.loads(plan)[0]['Plan']
        assert node['Node Type'] == 'Bitmap Heap Scan', node
        assert 'Filter' not in node
        out.append((op, right, value, str(round(node['Actual Rows'] + node.get('Rows Removed by Index Recheck', 0)))))
    return out


asked = []
for _ in range(120):
    asked.append(('@>', 'jsonb', json.dumps(document(rnd.choice([0, 1, 2])), ensure_ascii=False)))
for w in WORDS + [LONG + 'a', 'nothing']:
    asked.append(('?', 'text', w))
for op in ('?|', '?&'):
    for _ in range(20):
        inner = [rnd.choice(WORDS + [None]) for _ in range(rnd.randint(0, 3))]
        asked.append((op, 'text[]', '{' + ','.join('NULL' if w is None else '"%s"' % w for w in inner) + '}'))
paths = [rnd.choice(['', '', 'strict ']) + path() for _ in range(150)]
tests = [rnd.choice(['', '', 'strict ']) + predicate(0).replace('@', '$') for _ in range(200)]
asked += [('@?', 'jsonpath', p) for p in paths] + [('@@', 'jsonpath', p) for p in tests]
by_path = [a for a in asked if a[0] in ('@>', '@?', '@@')]
rows = [('jsonb_ops', *r) for r in candidates('gin', 'jsonb_ops', docs, asked)]
rows += [('jsonb_path_ops', *r) for r in candidates('gin', 'jsonb_path_ops', docs, by_path)]
asked = [('@@', 'tsquery', q) for q in queries]
rows += [('gin', *r) for r in candidates('gin', 'tsvector_ops', vectors, asked)]
for length in (1, 20, 124):
    rows += [(f'gist{length}', *r) for r in candidates('gist', 'tsvector_ops', vectors, asked, f'(siglen={length})')]
asked = [(op, 'tsquery', q) for q in queries[:60] for op in ('@>', '<@')]
rows += [('tsquery', *r) for r in candidates('gist', 'tsquery_ops', queries, asked)]
for kind in RANGES:
    one, many = ('numrange', 'nummultirange') if kind == 'numrange' else ('int4range', 'int4multirange')
    asked = []
    for _ in range(14):
        for op in ('<<', '&<', '&&', '&>', '>>', '-|-', '@>', '<@'):
            asked += [(op, one, RANGES[one]()), (op, many, spans())]
        asked += [('=', kind, rnd.choice(ranges[kind])), ('@>', one[:-5].replace('num', 'numeric'), str(rnd.randint(-60, 60)))]
    asked += [('=', kind, '{}' if kind == many else 'empty')]
    cls = 'multirange_ops' if kind == many else 'range_ops'
    rows += [(kind, *r) for r in candidates('gist', cls, ranges[kind], asked)]
write('queries.tsv', rows)


# How a full page is split.
def split(name, cls, kind, make, options=''):
    values = [make() for _ in range(900)]
    found = sql(f"""
        drop table if exists p; create table p(id int, v {kind}); create index pi on p using gist(v {cls}{options});
        create temp table input(n int, v {kind}); insert into input values {','.join(f'({n},{lit(v)})' for n, v in enumerate(values))};
        create temp table output(what text, a text, b text);
        do $$ declare r record; last int; begin
          for r in select * from input order by n loop
            insert into p values (r.n, r.v);
            if last is null and pg_relation_size('pi') > 8192 then
              last := r.n;
              insert into output select 'key', itemoffset || '', encode(key_data, 'hex') || '|' || keys
                from gist_page_items_bytea(get_raw_page('pi', 0)) join gist_page_items(get_raw_page('pi', 0), 'pi')
                using (itemoffset);
              insert into output select 'page' || b, itemoffset || '', p.id || '' from generate_series(1, 2) b,
                gist_page_items_bytea(get_raw_page('pi', b)) i, p where p.ctid = i.ctid;
            elsif last is not null then
              -- Where the next one goes.
              insert into output select 'more', r.n || '', b || '' from generate_series(1, 2) b,
                gist_page_items_bytea(get_raw_page('pi', b)) i, p where p.ctid = i.ctid and p.id = r.n;
              exit;
            end if;
          end loop;
          insert into output values ('last', last || '', pg_relation_size('pi') || '');
        end $$;
        select what, a, coalesce(b, '') from output order by what, a::int;
        select n, v from input order by n;""")
    out = {}
    for r in found:
        if not r[0].isdigit():
            out.setdefault(r[0], []).append((r[1], r[2]))
    shown = [r[1] if len(r) > 1 else '' for r in found if r[0].isdigit()]
    last, size = out['last'][0]
    assert size == '24576', out['last']
    count = int(last) + 1
    pages = [','.join(b for _, b in out[f'page{n}']) for n in (1, 2)]
    both = [b.split('|', 1) for _, b in out['key']]
    both = [gist_key(kind, bytes.fromhex(b)[8:], shown) for b, shown in both]
    more = out.get('more', [])
    return (name, '\x1e'.join(shown[:count]), *pages, *both, '\x1e'.join([shown[int(n)] for n, _ in more]), ' '.join(b for _, b in more))


rows = []
for length in (1, 20, 124):
    for most in (5, 40, 170):
        rows.append(split(f'gist{length}', 'tsvector_ops', 'tsvector', lambda: vector(most), f'(siglen={length})'))
for _ in range(4):
    rows.append(split('tsquery', 'tsquery_ops', 'tsquery', query))
for kinds in ('n', 'n', 'l', 'u', 'b', 'e', '', 'lub', 'lue', 'llllue', 'be', 'nb'):
    rows.append(split('int4range', 'range_ops', 'int4range', lambda: span(kinds)))
    rows.append(split('numrange', 'range_ops', 'numrange', lambda: fine_span(kinds)))
rows.append(split('int4multirange', 'multirange_ops', 'int4multirange', spans))
write('splits.tsv', rows)
