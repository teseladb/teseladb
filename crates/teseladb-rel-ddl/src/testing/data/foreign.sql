create table pk (a int4 primary key, b int4 unique, c text);
create table fk (x int4, y int4);
insert into pk values (1, 10, 'a'), (2, 20, 'b');
insert into fk values (1, 10), (null, 20);
alter table fk add foreign key (x) references pk;
insert into fk values (3, null);
alter table fk add constraint fk_b foreign key (y) references pk (b) on delete cascade on update set null deferrable;
alter table fk add constraint fk_bad foreign key (x) references pk (c);
alter table fk add constraint fk_bad foreign key (x, y) references pk;
alter table fk add constraint fk_bad foreign key (nope) references pk;
alter table fk add constraint fk_bad foreign key (x) references nope;
\rel fk
\rel pk
\trg fk
\trg pk
alter table fk drop constraint fk_x_fkey;
insert into fk values (7, null);
alter table fk add foreign key (x) references pk;
alter table fk add foreign key (x) references pk not valid;
alter table fk validate constraint fk_x_fkey;
delete from fk where x = 7;
alter table fk validate constraint fk_x_fkey;
create table r1 (a int4 references pk on delete restrict on update restrict deferrable initially deferred);
\trg pk
drop table r1;
create table r2 (a int4 references pk on delete cascade on update cascade deferrable initially deferred);
\trg pk
drop table r2;
create table r3 (a int4 references pk on delete set null on update set null deferrable initially deferred);
\trg pk
drop table r3;
create table r4 (a int4 default 1 references pk on delete set default on update set default deferrable initially deferred);
\trg pk
drop table r4;
create table r5 (a int4 references pk on delete no action on update cascade deferrable initially deferred);
\trg pk
alter table r5 alter constraint r5_a_fkey not deferrable;
\trg pk
\trg r5
alter table r5 alter constraint r5_a_fkey deferrable initially deferred;
\trg pk
\trg r5
alter table r5 alter constraint r5_a_fkey not enforced;
\trg pk
\rel r5
insert into r5 values (99);
alter table r5 alter constraint r5_a_fkey enforced;
delete from r5;
alter table r5 alter constraint r5_a_fkey enforced;
\trg pk
\rel r5
alter table pk drop column a;
alter table pk alter column a type int8;
\rel r5

-- A key that stops being enforced and changes when it waits.
create table late_pk (a int primary key);
create table late_fk (a int references late_pk deferrable initially deferred) partition by list (a);
create table late_fk1 partition of late_fk for values in (1);
alter table late_fk alter constraint late_fk_a_fkey not enforced not deferrable;
\rel late_fk
\rel late_fk1
alter table late_fk alter constraint late_fk_a_fkey enforced;
\trg late_fk1
-- The partition of what is attached is the one the key points to.
create table k6 (a int primary key) partition by list (a);
create table k61 partition of k6 for values in (1);
create table f6 (a int references k61) partition by list (a);
alter table f6 attach partition k6 for values in (1);
alter table k6 add foreign key (a) references k61;
