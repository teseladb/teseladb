insert into pool select 'bool', unnest(array['t', 'f']);
insert into pool select '"char"', unnest(array['a', 'b', '', ' ', '~', '\200', '\377', '0', 'ñ']);
insert into pool select 'int2', unnest(array['0', '1', '-1', '2', '32767', '-32768']);
insert into pool select 'int4', unnest(array['0', '1', '-1', '2', '97', '128', '-129', '65535', '2147483647', '-2147483648']);
insert into pool select 'int8', unnest(array['0', '1', '-1', '29', '4294967295', '4294967296', '9223372036854775807', '-9223372036854775808']);
insert into pool select 'float4', unnest(array['0', '-0', '1.5', 'NaN', 'Infinity', '-1e30']);
insert into pool select 'float8', unnest(array['0', '-0', '1.5', 'NaN', 'Infinity', '-1e300', '0.1']);
insert into pool select 'numeric', unnest(array['0', '0.00', '1.50', '-1.5', '16', '1e30', 'NaN', 'Infinity', '18446744073709551615', '99999999999999999999']);
insert into pool select 'oid', unnest(array['0', '1', '1234', '2147483648', '4294967295', '-1']);
insert into pool select 'xid', unnest(array['0', '1', '2', '3', '1234', '2147483648', '2147483651', '4294967295']);
insert into pool select 'cid', value from pool where type = 'xid'::regtype;
insert into pool select 'oid8', unnest(array['0', '1', '4294967296', '18446744073709551615', '9223372036854775808']);
insert into pool select 'xid8', unnest(array['0', '3', '4294967296', '18446744073709551615', '9223372036854775808']);
insert into pool select 'pg_lsn', unnest(array['0/0', '0/1', '16/B374D848', 'FFFFFFFF/FFFFFFFF', '1/0', '80000000/0']);
insert into pool select 'tid', unnest(array['(0,0)', '(0,1)', '(1,2)', '(4294967295,65535)', '(1048575,99)', '(-1,0)']);
insert into pool select 'text', unnest(array['', 'a', 'A', 'abc', 'ab', 'añb', 'the quick brown fox jumps', 'twelve bytes', 'hello world!!']);
insert into pool select 'name', value from pool where type = 'text'::regtype;
insert into pool select 'bytea', unnest(array['', '\x00', '\xff', '\x0102', '\x000102030405060708090a0b', '\x000102030405060708090a0b0c0d']);
insert into pool select 'uuid', unnest(array['a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '00000000-0000-0000-0000-000000000000']);
insert into pool select 'cstring', unnest(array['', ' ', '0', '1', '-1', ' 42 ', '4294967295', '4294967296', '-2147483648', '-2147483649',
  '0x1F', '1_0', '18446744073709551615', '18446744073709551616', 'abc', '12x', '0/0', 'F/F', '0/FFFFFFFF0', '/1', 'G/0', '1/',
  '(0,1)', '( 1 , 2 )', '(1,2', '(1,65536)', '(4294967296,1)', '(-1,1)', 't', 'TRUE', 'tru', 'truer', 'n', 'of', 'on', ' no ',
  '\101', '\1012', '\8', 'ab']);
select choose(40, '{"char",oid,xid,cid,oid8,xid8,pg_lsn,tid}', '{bool,int4,int8,int2,numeric,cstring,text}',
  '^(pg_|to_|has_|text_|regclass|array|name|lo_|be_|current|xid8_|mxid_|currtid|unique_key|anyenum|charlike|format_type|binary_|shobj|obj_|col_|text|rtrim|row_security|xid_age)');
insert into chosen select oid, 40 from pg_proc where prosrc in ('pg_lsn_in', 'pg_lsn_out', 'pg_lsn_eq', 'pg_lsn_ne', 'pg_lsn_lt',
  'pg_lsn_le', 'pg_lsn_gt', 'pg_lsn_ge', 'pg_lsn_larger', 'pg_lsn_smaller', 'pg_lsn_mi', 'pg_lsn_pli', 'pg_lsn_mii', 'pg_lsn_cmp');
select draw();
insert into chosen select oid, 40 from pg_proc where prosrc ~ '^hash' and prosrc !~ 'date|array|record|range|vector|bpchar|time|inet|macaddr'
  and proargtypes[0] <> all('{internal,anyenum,aclitem,interval}'::regtype[]);
insert into chosen select oid, 20 from pg_proc where prosrc in ('pg_lsn_hash', 'pg_lsn_hash_extended');
select draw();
