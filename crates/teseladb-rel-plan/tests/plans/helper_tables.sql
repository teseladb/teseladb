-- Functions with a helper that a user gave them (those of the test `misc_functions` of the reference, and other names of the
-- helpers of the catalogs), in a database of their own.
select setseed(0.5);
create table many (unique1 int, unique2 int, body text collate "C");
insert into many select (i * 7919) % 10000, i - 1, 'text ' || i from generate_series(1, 10000) i;
create unique index many_unique1 on many (unique1);
create index many_body on many (body);
create table texts (f1 text);
insert into texts values ('doh!'), ('hi de ho neighbor');
vacuum analyze many, texts;
create function regress_helper(internal) returns internal
    as '$libdir/regress', 'test_support_func' language c strict;
create function regress_table(internal) returns internal
    as '$libdir/regress', 'test_inline_in_from_support_func' language c strict;
create function like_helper(internal) returns internal as 'textlike_support' language internal strict;
create function number_helper(internal) returns internal as 'window_row_number_support' language internal strict;
create function series_helper(internal) returns internal as 'generate_series_int4_support' language internal strict;
create function plain_eq(int, int) returns bool language internal strict immutable parallel safe as 'int4eq';
create function my_eq(int, int) returns bool language internal strict immutable parallel safe as 'int4eq'
    support regress_helper;
create function my_series(int, int) returns setof int language internal strict immutable parallel safe
    as 'generate_series_int4' support regress_helper;
create function their_series(int, int) returns setof int language internal strict immutable parallel safe
    as 'generate_series_int4' support series_helper;
create function my_like(text, text) returns bool language internal strict immutable parallel safe as 'textlike'
    support like_helper;
create function my_number() returns bigint language internal window immutable parallel safe as 'window_row_number'
    support number_helper;
create function from_table(name text, tablename text, filter text) returns setof text language plpgsql stable as
    'begin return query execute format(''select %I::text from %I'', name, tablename); end' support regress_table;
