/* it starts */
\echo Use "CREATE EXTENSION one" to load this file. \quit
create table kept (a int primary key, b text);
create sequence numbers;
select pg_extension_config_dump('kept', 'where a > 1');
select pg_extension_config_dump('numbers', '');
insert into kept (a, b) values (1, 'x');
create view seen as select a from kept;
