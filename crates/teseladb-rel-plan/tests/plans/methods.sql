select * from found where k = 7
%%
select id from found where k = 7 and at < 500
%%
select * from found where k in (7, 8, 9)
%%
select * from found where k is null
%%
select * from found where k > 7
%%
select s.id, f.id from small s, found f where f.k = s.v
%%
select s.id, f.id from small s join found f on f.k = s.v where s.id < 3
%%
select count(*) from found where k = 7 or k = 9
%%
select * from found where t = 'k7'
%%
select t from found where t = 'k7'
%%
select t from found where t ^@ 'k77'
%%
select * from found where t like 'k77%'
%%
select * from found where t < 'k1'
%%
select * from found where t ~<~ 'k1' and t ~>~ 'k05'
%%
select t from found
%%
select * from found where t in ('k1', 'k2')
%%
select * from found where tags @> array[7]
%%
select * from found where tags @> array[7, 1007]
%%
select * from found where tags && array[7, 8, 9]
%%
select * from found where tags <@ array[7, 107, 1007]
%%
select * from found where tags = array[7, 107, 1007]
%%
select * from found where tags @> '{}'
%%
select * from found where tags && '{}'
%%
select * from found where tags @> null
%%
select * from found where doc @@ any (array['a1 & b41'::tsquery, 'b2'::tsquery, null])
%%
select * from found where j @> any (array['{"a": 7}'::jsonb, '{}'::jsonb])
%%
select * from found where tags @> array[7] and tags && array[1007, 1057]
%%
select * from found where doc @@ 'a1'::tsquery
%%
select * from found where doc @@ 'a1 & b41'::tsquery
%%
select * from found where doc @@ 'a1 | b41'::tsquery
%%
select * from found where doc @@ 'b4:*'::tsquery
%%
select * from found where doc @@ '!b4'::tsquery
%%
select * from found where doc @@ to_tsquery('simple', 'b4')
%%
select * from found where doc @@ 'b4'::tsquery and tags @> array[4]
%%
select * from found where doc @@ 'b4'::tsquery and tags @> array[4] and code > 10
%%
select * from found where tags @> array[4] and code > 5
%%
select * from found where j @> '{"a": 7}'
%%
select * from found where j @> '{"a": 7, "b": [3]}'
%%
select * from found where j ? 'a'
%%
select * from found where j ?| array['a', 'z']
%%
select * from found where j @? '$.b[*] ? (@ == 7)'
%%
select * from found where j @@ '$.a == 7'
%%
select * from found where j @> '{}'
%%
select s.id, f.id from small s, found f where f.tags @> array[s.id]
%%
select t.x, f.id from tiny t, found f where f.tags @> array[t.x] and f.tags && array[t.y]
%%
select * from found where pt <@ box '(1,1),(3,3)'
%%
select pt from found where pt <@ box '(1,1),(3,3)'
%%
select * from found where pt ~= point '(1,1)'
%%
select * from found order by pt <-> point '(3,3)' limit 5
%%
select pt from found order by pt <-> point '(3,3)' limit 5
%%
select id, pt <-> point '(3,3)' from found order by point '(3,3)' <-> pt limit 5
%%
select * from found order by pt <-> point '(3,3)' desc limit 5
%%
select * from found order by pt <-> point '(3,3)', id limit 5
%%
select * from found order by pt <-> point '(3,3)'
%%
select * from found where pt <@ box '(1,1),(30,30)' order by pt <-> point '(3,3)' limit 5
%%
select * from found where at < 300 order by pt <-> point '(3,3)' limit 5
%%
select s.id, (select f.id from found f order by f.pt <-> point(s.id, s.v) limit 1) from small s
%%
select s.id, n.id from small s, lateral (select f.id from found f order by f.pt <-> point(s.id, s.v) limit 2) n
%%
select * from found where pq <@ box '(1,1),(3,3)'
%%
select pq from found where pq <@ box '(1,1),(3,3)'
%%
select pq from found order by pq <-> point '(3,3)' limit 5
%%
select * from found where pq << point '(3,3)'
%%
select * from found where r && int4range(100, 105)
%%
select r from found where r @> 100
%%
select r, id from found where r @> 100
%%
select * from found where r @> 100 and id > 90
%%
select * from found where r = int4range(100, 105)
%%
select * from found where r is null
%%
select r from found
%%
select f.id, g.id from found f, found g where f.r && g.r and f.id < 10
%%
select * from found where at between 100 and 300
%%
select * from found where at < 10000
%%
select * from found where at = 77
%%
select * from found where at in (77, 7777)
%%
select count(*) from found where at > 19000 and code < 40
%%
select * from found where code = 7
%%
select * from found where code < 40
%%
select * from found where k + 1 = 7
%%
select * from found where at < 500 and tags @> array[7]
%%
select * from found where at < 500 or tags @> array[7]
%%
select s.id, f.id from small s, found f where f.at = s.id
%%
select min(at) from found
%%
select * from found where at < 5000 and k = 7 and t = 'k7'
%%
set enable_seqscan = off;
select * from found where at < 10000
%%
set enable_seqscan = off;
select * from found where code = 7
%%
set enable_seqscan = off;
select * from found where k + 1 = 7
%%
set enable_seqscan = off;
select * from found where tags <@ array[7, 107]
%%
set enable_seqscan = off;
select * from found where doc @@ '!b4'::tsquery
%%
set enable_seqscan = off;
select * from found where tags @> '{}'
%%
set enable_seqscan = off;
select * from found where tags @> null
%%
set enable_seqscan = off;
select * from found where j @> '{}'
%%
set enable_seqscan = off;
select * from found where t < 'k1'
%%
set enable_seqscan = off;
select * from found where tags = '{}'
%%
set enable_seqscan = off;
select * from found where at is null
%%
set enable_bitmapscan = off;
select * from found where k = 7
%%
set enable_bitmapscan = off;
select * from found where k in (7, 8)
%%
set enable_bitmapscan = off;
select * from found where t = 'k7'
%%
set enable_bitmapscan = off;
select * from found where t like 'k77%'
%%
set enable_bitmapscan = off;
select * from found where r && int4range(100, 105)
%%
set enable_bitmapscan = off;
select * from found where r is null
%%
set enable_bitmapscan = off;
select * from found where pt <@ box '(1,1),(3,3)'
%%
set enable_bitmapscan = off;
select * from found where tags @> array[7]
%%
set enable_bitmapscan = off; set enable_seqscan = off;
select * from found where k in (7, 8)
%%
set enable_bitmapscan = off; set enable_seqscan = off;
select * from found where at < 3
%%
set enable_bitmapscan = off; set enable_seqscan = off;
select * from found where tags @> array[7]
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from found where tags && array[7, 8, 9]
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select * from found where at < 5000
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select t from found where t < 'k5'
%%
set max_parallel_workers_per_gather = 4; set min_parallel_table_scan_size = 0; set min_parallel_index_scan_size = 0; set parallel_setup_cost = 0; set parallel_tuple_cost = 0;
select count(*) from found where k = 7
