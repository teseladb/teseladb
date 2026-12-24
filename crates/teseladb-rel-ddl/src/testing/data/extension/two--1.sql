create table two_t (a int references @extschema:one@.kept (a));
create view @extschema@.two_v as select b from kept;
alter table two_t owner to @extowner@;
