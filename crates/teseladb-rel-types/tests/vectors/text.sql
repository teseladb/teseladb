select setseed(0.29);
insert into pool select 'text', unnest(array['', 'a', 'A', ' ', 'ab', 'abc', 'Straße', 'ΑΣΣ ΑΣ', 'ñandú', 'ÑANDÚ', 'NÃ', 'abababab', 'aXbXc',
  'hello wORLD''s x.y', 'a%b_c', '%b%', '_a%', 'a\%b', 'ab\', '\', '%', '_', '%_%', '100%', 'joe,,adam', ',', ',,', '  x  ', 'ab  ', E'\n\t',
  '日本語', '😀 é', 'e' || U&'\0301', 'ﬁ', 'select', 'Foo', 'foo_1', '1foo', 'it''s "q"', 'a\b', 'text more than sixty-three bytes long, to see where a name ends ññññññ']);
insert into pool select 'name', value from pool where type = 'text'::regtype;
insert into pool select 'bpchar', unnest(array['', ' ', 'a', 'a  ', 'ab', 'ab ', 'b', 'ñ ', 'ñandú  ', 'A']);
insert into pool select 'varchar', value from pool where type = 'text'::regtype;
insert into pool select '"char"', unnest(array['a', '', ' ', '\200', 'Z']);
insert into pool select 'bool', unnest(array['t', 'f']);
insert into pool select 'int2', unnest(array['0', '1', '-1', '32767', '-32768']);
insert into pool select 'int4', unnest(array['0', '1', '2', '3', '5', '7', '9', '-1', '-3', '2147483647', '-2147483648']);
insert into pool select 'int8', unnest(array['0', '1', '2', '7', '9', '15', '16', '-1', '4294967296', '9223372036854775807', '-9223372036854775808']);
insert into pool select 'oid', unnest(array['0', '1', '4294967295']);
insert into pool select 'uuid', unnest(array['a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', '00000000-0000-0000-0000-000000000000', 'ffffffff-ffff-ffff-ffff-ffffffffffff',
  '019535d9-3df7-79fb-b466-fa907fa17f9e', 'c232ab00-9414-11ec-b3c8-9f6bdeced846', '41db1265-8bc1-4ab3-992f-885799a4af1d']);
insert into pool select 'bytea', unnest(array['', '\x00', '\xff', '\x5c', '\x610062', '\x6162', '\x62', '\xdeadbeef', '\x80', '\x000102030405060708090a0b0c0d0e0f',
  '\x25', '\x5f62', '\x6125', '\x255c', '\x74686520717569636b2062726f776e20666f78206a756d7073206f76657220746865206c617a7920646f6720616e642074686520666f7820676f6573206f6e20616e64206f6e']);
insert into pool select 'cstring', unnest(array['', ' ', 'abc', 'ab  ', 'ñandú', '\x', '\xdeadBEEF', '\xde ad', '\xd', '\xzz', 'a\\b', 'a\001b', '\400', '\', 'a\b',
  '{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11}', 'a0eebc999c0b4ef8bb6d6bb9bd380a11', 'a0ee-bc99-9c0b-4ef8-bb6d-6bb9-bd38-0a11', '{a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a11', 'a0eebc99-9c0b-4ef8-bb6d-6bb9bd380a1g']);
select choose(40, '{text,name,bytea,varchar,bpchar,uuid}', '{int2,int4,int8,bool,cstring,oid,"char"}',
  '^(pg_(convert|size|get|has|read|ls|stat|tab|rel|show|current|notify|ident|input|blocking|logical|create|drop|switch|import|colum|settings|lo|collation|xact|encoding|sync|repl|safe|is_|index|describe|table|filenode|partition|type|split|char)|regexp|text(regex|ic?regex)|name(ic)?regex|.*regex|similar|to_(reg|date|timestamp|number|char|tsv|tsq|asc)|int4_to_|int8_to_|has_|row_security|current_|session_|format_type|parse_|cash|lo_|be_|convert|binary_|length_in|uuid_extract_t|text_(date|time|xml|regclass)|xml|nextval|amvalid|obj_|col_|shobj|make_|date_|unicode|ts_|satisfies|repeat|[lr]pad|json|inet|macaddr|bit|setseed|set_config|show|getdatabase|query_|table_|schema_|cursor|database_|unique|currtid|gen_|.*recv|cluster|PG_|jit|numeric|float|hash(name|text|bytea|varlena)|bpchar_name)');
insert into chosen select min(oid::int)::oid, 60 from pg_proc where prosrc in ('byteain', 'uuid_in', 'textlike', 'textnlike', 'texticlike', 'bytealike', 'like_escape',
  'split_part', 'translate', 'textpos', 'bpcharin', 'varcharin', 'bpchar', 'varchar', 'bpchar_name') group by prosrc;
insert into chosen select oid, 20 from pg_proc where prosrc in ('to_ascii_enc', 'to_ascii_encname', 'to_ascii_default', 'PG_char_to_encoding', 'PG_encoding_to_char', 'unicode_assigned');
insert into special select 'to_ascii_enc', 2, unnest(array['7', '8', '9', '16', '29', '6', '-1', '42']);
insert into special select 'to_ascii_encname', 2, unnest(array['latin1', 'LATIN-2', 'latin 9', 'win1250', 'utf8', 'nope', '']);
insert into special select 'PG_char_to_encoding', 1, unnest(array['latin1', 'LATIN-2', 'win949', 'mskanji', 'utf8', 'nope', '', 'Shift_JIS_2004', 'mule_internal']);
insert into special select 'PG_encoding_to_char', 1, generate_series(-1, 43)::text;
insert into special select s, 3, v from unnest(array['bpcharin', 'varcharin']) s, unnest(array['-1', '3', '4', '5', '6', '9']) v;
insert into special select s, 2, v from unnest(array['bpchar', 'varchar']) s, unnest(array['-1', '5', '6', '7', '9', '12']) v;
insert into special select s, 1, v from unnest(array['bpchartypmodout', 'varchartypmodout']) s, unnest(array['-1', '4', '5', '14']) v;
insert into special select 'chr', 1, unnest(array['0', '-1', '65', '241', '8364', '55296', '57343', '57344', '65534', '65535', '65536', '128512', '1114111', '1114112']);
select draw();
insert into chosen select oid, 25 from pg_proc where prosrc in ('repeat', 'lpad', 'rpad');
insert into special select s, 2, v from unnest(array['repeat', 'lpad', 'rpad']) s, unnest(array['-1', '0', '1', '2', '5', '11', '2147483647']) v;
insert into chosen select oid, 60 from pg_proc where prosrc in ('unicode_normalize_func', 'unicode_is_normalized', 'unistr', 'binary_encode', 'binary_decode');
insert into special select s, 2, unnest(array['NFC', 'nfd', 'NFKC', 'NFKD', 'x']) from unnest(array['unicode_normalize_func', 'unicode_is_normalized']) s;
insert into special select 'unistr', 1, unnest(array['\0064at\+0000E9', '\\', '\u00f1', '\U0001F600', '\D83D\DE00', '\D83D', '\D83Dx', '\DE00', '\00', '\x', '\U00110000', '\0000', 'plain', '\D83D\\', '\006', '\+00006']);
insert into special select 'binary_encode', 2, unnest(array['hex', 'base64', 'BASE64', 'base64url', 'base32hex', 'escape', 'none']);
insert into special select 'binary_decode', 2, unnest(array['hex', 'base64', 'base64url', 'base32hex', 'escape', 'none']);
insert into special select 'binary_decode', 1, unnest(array['', 'dG hl', 'dGhl', 'dGg=', 'dA==', 'dA', 'dGg', 'dA=', '=', 'd=', 'dGhlIA==', 'dG-_', 'dG+/', 'dA==x', 'é', '0a FF', '0 a', 'abc', 'xyz', 'CO======',
  'co', 'CPNMU===', 'CPNMUOG=', 'CPNMUOJ1', 'CPNMUOJ1E8======', 'C', 'CO=1', '\001\\', '\5', 'W']);
select draw();
insert into chosen select oid, 20 from pg_proc where prosrc in ('byteaout', 'bytea_substr', 'byteacat', 'bytea_reverse');
select draw('bytea_output=escape');
insert into chosen select oid, 20 from pg_proc where prosrc = 'quote_ident';
select draw('quote_all_identifiers=on');
