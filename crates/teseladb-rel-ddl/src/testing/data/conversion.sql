-- CREATE CONVERSION: its encodings, its function and the default of a schema.
create conversion mine for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
select conname, pg_encoding_to_char(conforencoding), pg_encoding_to_char(contoencoding), conproc, condefault, conowner = 10 as own from pg_conversion where connamespace = 'lane'::regnamespace;
select * from (select pg_describe_object(classid, objid, objsubid) as one, pg_describe_object(refclassid, refobjid, refobjsubid) as other, deptype from pg_depend where classid = 'pg_conversion'::regclass and objid = (select oid from pg_conversion where conname = 'mine')) d order by one collate "C", other collate "C";
create conversion mine for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
create default conversion def for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
create default conversion def2 for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
create default conversion back for 'UTF8' to 'LATIN1' from utf8_to_iso8859_1;
create conversion bad for 'nothing' to 'UTF8' from iso8859_1_to_utf8;
create conversion bad for 'LATIN1' to 'nothing' from iso8859_1_to_utf8;
create conversion bad for 'SQL_ASCII' to 'UTF8' from iso8859_1_to_utf8;
create conversion bad for 'UTF8' to 'SQL_ASCII' from iso8859_1_to_utf8;
create conversion bad for 'LATIN1' to 'UTF8' from nothere;
create conversion bad for 'LATIN1' to 'UTF8' from utf8_to_iso8859_1;
create conversion bad for 'LATIN2' to 'UTF8' from iso8859_1_to_utf8;
create function wrong(int, int, cstring, internal, int, bool) returns text language internal as 'textin';
create conversion bad for 'LATIN1' to 'UTF8' from wrong;
create conversion noschema.bad for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
comment on conversion mine is 'a comment';
comment on conversion nothere is 'a comment';
select (select description from pg_description where objoid = o.oid and classoid = 'pg_conversion'::regclass) from pg_conversion o where conname = 'mine';
alter conversion mine rename to def;
alter conversion mine rename to other;
drop conversion mine;
drop conversion if exists mine;
drop conversion def;
create default conversion def for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
\role converter
create function closed(int, int, cstring, internal, int, bool) returns int language internal as 'int4in';
revoke execute on function closed(int, int, cstring, internal, int, bool) from public;
grant usage on schema lane to converter;
\as converter
create conversion lane.his for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
\as
grant create on schema lane to converter;
\as converter
create conversion his for 'LATIN1' to 'UTF8' from closed;
create conversion his for 'LATIN1' to 'UTF8' from iso8859_1_to_utf8;
select conowner::regrole from pg_conversion where conname = 'his';
drop conversion other;
\as
drop conversion his, other, def, back;
select count(*) from pg_conversion where connamespace = 'lane'::regnamespace;
