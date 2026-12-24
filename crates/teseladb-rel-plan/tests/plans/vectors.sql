select id from near order by v <-> '[1,2,3]' limit 5
%%
select id, v <-> '[1,2,3]' from near order by v <-> '[1,2,3]' limit 5
%%
select id from near order by v <=> '[1,2,3]' limit 5
%%
select id from near order by v <#> '[1,2,3]' limit 5
%%
select id from near order by v <+> '[1,2,3]' limit 5
%%
select id from near where kind = 3 order by v <+> '[1,2,3]' limit 5
%%
select id from near where kind = 3 order by v <-> '[1,2,3]' limit 5
%%
select id from near where kind = 3 order by v <-> '[1,2,3]' limit 500
%%
select id from near order by v <-> '[1,2,3]' limit 3000
%%
select id from near order by v <-> '[1,2,3]'
%%
set enable_seqscan = off;
select id from near order by v <-> '[1,2,3]'
%%
select id from near order by v <-> '[1,2,3]' desc limit 5
%%
select id from near order by v <-> '[1,2,3]', id limit 5
%%
select id from near where v <-> '[1,2,3]' < 2 order by v <-> '[1,2,3]' limit 5
%%
select id from near where v = '[1,2,3]'
%%
set enable_seqscan = off;
select id from near where v <-> '[1,2,3]' < 2
%%
set hnsw.ef_search = 100;
select id from near order by v <-> '[1,2,3]' limit 5
%%
set hnsw.ef_search = 1000;
select id from near order by v <=> '[1,2,3]' limit 5
%%
set hnsw.iterative_scan = off;
select id from near order by v <-> '[1,2,3]' limit 5
%%
set ivfflat.probes = 10;
select id from near order by v <#> '[1,2,3]' limit 5
%%
set ivfflat.probes = 40;
select id from near order by v <#> '[1,2,3]' limit 5
%%
set ivfflat.probes = 1;
select id from near order by h <-> array_fill(1::real, array[40])::halfvec(40) limit 5
%%
select id from near order by h <-> (select h from near where id = 7) limit 5
%%
select id from few order by v <-> '[1,2,3]' limit 5
%%
set enable_seqscan = off;
select id from few order by v <-> '[1,2,3]' limit 5
%%
select f.id, n.id from few f, lateral (select id from near order by near.v <-> f.v limit 3) n
%%
select f.id, n.id from few f join near n on f.id = n.id order by n.v <-> '[1,2,3]' limit 3
%%
select id from near where id < 100 order by v <-> '[1,2,3]' limit 5
%%
select count(*) from near where v is not null
%%
select v from near order by id
%%
select id from near order by id
%%
select v from near where id > 0 order by id
