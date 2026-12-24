set client_min_messages = error;
create extension if not exists cube;
create extension if not exists earthdistance;
set extra_float_digits = 1;
create temp table p (id serial, p point);
insert into p (p) values ('(0,0)'), ('(180,0)'), ('(-180,0)'), ('(87.6,41.8)'), ('(106.7,35.1)'), ('(0,90)'), ('(0,-90)'), ('(-3.7,40.4)'), ('(359,12.5)'), ('(1000,95)');
select a.p || E'\t' || b.p || E'\t' || geo_distance(a.p, b.p) from p a, p b order by a.id, b.id;
