-- The tables of the plans with the access methods of an extension, in a database of their own.
create extension vector;
select setseed(0.5);
create table near (
    id int primary key,
    v vector(3),
    h halfvec(40),
    wide vector(1500),
    kind int,
    body text
);
insert into near
select i, format('[%s,%s,%s]', random(), random(), random())::vector,
    array_fill(random()::real, array[40])::halfvec(40), null,
    i % 10, 'text ' || i % 500
from generate_series(1, 6000) i;
create index near_l2 on near using hnsw (v vector_l2_ops);
create index near_cosine on near using hnsw (v vector_cosine_ops) with (m = 6, ef_construction = 20);
create index near_inner on near using ivfflat (v vector_ip_ops) with (lists = 40);
create index near_half on near using ivfflat (h halfvec_l2_ops) with (lists = 10);
create index near_part on near using hnsw (v vector_l1_ops) where kind = 3;
create table few (id int primary key, v vector(3));
insert into few select i, format('[%s,2,3]', i)::vector from generate_series(1, 50) i;
create index few_l2 on few using hnsw (v vector_l2_ops);
-- The method of the searches is not in the reference. It is made here with the handler of another one, and the tests give it
-- its own.
create function tesela_search_handler(internal) returns index_am_handler language internal as 'hashhandler';
create access method tesela_search type index handler tesela_search_handler;
create function tesela_matches(text, text) returns bool
    language internal stable strict parallel restricted cost 1000000 as 'texteq';
create operator @@@ (leftarg = text, rightarg = text, function = tesela_matches, restrict = contsel, join = contjoinsel);
create operator class tesela_text_ops default for type text using tesela_search as
    operator 1 @@@ (text, text), function 1 hashtext(text);
create table searched (id int primary key, body text);
insert into searched select i, 'text ' || i from generate_series(1, 5000) i;
create index searched_body on searched using tesela_search (body);
vacuum (analyze) near, few, searched;
create function tesela_score(searched) returns int language internal stable strict parallel restricted as 'hash_record';
create table searched_few (id int primary key, body text, place int);
insert into searched_few select i, 'text ' || i, i from generate_series(1, 20) i;
create index searched_few_body on searched_few using tesela_search (body);
vacuum (analyze) searched_few;
