-- Outside a block: every statement cleans what it leaves.
create role lane030_r;
create role lane030_c createdb;
create database lane030_x with location '/tmp' owner nobody;
create database lane030_x owner = lane030_r owner = lane030_c;
create database lane030_x nonsense = 1;
create database lane030_x oid = 3000;
create database lane030_x encoding = 77;
create database lane030_x encoding = 'sjis';
create database lane030_x encoding = 'nope';
create database lane030_x locale_provider = 'other';
create database lane030_x connection limit = -2;
create database lane030_x allow_connections = 'perhaps';
create database lane030_x template = 'nowhere';
create database lane030_x template = 'template0' strategy = 'magic';
create database lane030_x encoding = 'latin1';
create database lane030_x encoding = 'latin1' lc_collate 'C' lc_ctype 'C';
create database lane030_x lc_collate 'xx_YY';
create database lane030_x lc_ctype 'xx_YY';
create database lane030_x locale_provider libc template template0 lc_ctype 'nosuch';
create database lane030_x locale_provider icu template template0 lc_collate 'nosuch';
create database lane030_x lc_collate 'es_ES.ISO8859-1';
create database lane030_x lc_ctype 'es_ES.ISO8859-1';
create database lane030_x lc_collate 'es_ES.UTF-8';
create database lane030_x lc_ctype 'C';
create database lane030_x icu_locale 'en';
create database lane030_x icu_rules '&a < b';
create database lane030_x locale_provider libc template template0 builtin_locale 'C';
create database lane030_x locale_provider libc;
create database lane030_x locale_provider icu template template0 icu_locale 'x1' lc_collate 'C' lc_ctype 'C';
drop database lane030_x;
create database lane030_x locale_provider icu template template0 icu_locale 'nonsense';
drop database if exists lane030_x;
create database lane030_x locale_provider builtin template template0 locale 'en_US';
create database lane030_x locale_provider builtin template template0 builtin_locale 'nope';
create database lane030_x tablespace nospace;
create database lane030_x tablespace pg_global;
create database template1;
create database lane030_x oid = 5;
\as lane030_r
create database lane030_x;
drop database template1;
alter database template1 is_template false;
alter database template1 refresh collation version;
alter database template1 set work_mem = 100;
alter database template1 owner to lane030_r;
alter database template1 rename to other;
\as lane030_c
create database lane030_x owner lane030_r;
create database lane030_x tablespace pg_default;
create database lane030_x;
\db lane030_x
alter database lane030_x owner to lane030_r;
alter database lane030_x rename to lane030_y;
create database lane030_x template lane030_y;
\as lane030_r
create database lane030_z template lane030_y;
\as
drop database lane030_x;
alter database lane030_y owner to lane030_r;
\db lane030_y
\as lane030_r
alter database lane030_y rename to lane030_z;
\as
alter database lane030_y with is_template true allow_connections false connection limit 5;
\db lane030_y
drop database lane030_y;
alter database lane030_y is_template;
alter database lane030_y connection limit -5;
alter database lane030_y connection limit 5 connection limit 6;
alter database lane030_y with nonsense 1;
alter database lane030_y with tablespace pg_default connection limit 3;
alter database lane030_y tablespace nospace;
alter database lane030_y set tablespace pg_global;
alter database lane030_y set tablespace pg_default;
alter database lane030_y refresh collation version;
alter database lane030_y set work_mem = '1MB';
alter database lane030_y reset work_mem;
alter database lane030_y rename to template0;
drop role lane030_r;
drop database lane030_y with (force);
drop database lane030_y with (nonsense);
drop database if exists lane030_y;
alter database lane030_y is_template false;
drop database lane030_y;
drop database if exists lane030_y;
create database lane030_x template template0 locale_provider icu locale 'en_US' icu_rules '&a < b';
\db lane030_x
create database lane030_y template lane030_x icu_rules '&a < c';
create database lane030_y template lane030_x icu_locale 'de';
drop database lane030_x;
create database lane030_x template template0 locale_provider libc locale 'es_ES.UTF-8' oid = 900000 allow_connections false is_template true;
\db lane030_x
alter database lane030_x refresh collation version;
alter database lane030_x is_template false;
drop database lane030_x;
create database lane030_x template template0 lc_collate '' collation_version '7';
\db lane030_x
create database lane030_y template lane030_x;
alter database lane030_x refresh collation version;
\db lane030_x
drop database lane030_x;
alter database nowhere is_template false;
alter database nowhere refresh collation version;
alter database nowhere set work_mem = 100;
alter database nowhere owner to lane030_r;
alter database nowhere rename to other;
alter database nowhere set tablespace pg_default;
drop database nowhere;
drop role lane030_r, lane030_c;
