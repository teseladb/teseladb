set enable_bitmapscan = off;
select id from kinds where w like 'word12%'
%%
set enable_bitmapscan = off;
select id from kinds where w like 'word123'
%%
set enable_bitmapscan = off;
select id from kinds where w like 'word%5%x'
%%
set enable_bitmapscan = off;
select id from kinds where w like '%99%'
%%
select id from kinds where w not like 'word1%'
%%
set enable_bitmapscan = off;
select id from kinds where w ilike 'WORD1%'
%%
set enable_bitmapscan = off;
select id from kinds where w ilike '12%'
%%
select id from kinds where w not ilike '%9x'
%%
set enable_bitmapscan = off;
select id from kinds where w ~ '^word12'
%%
set enable_bitmapscan = off;
select id from kinds where w ~ '^word123$'
%%
set enable_bitmapscan = off;
select id from kinds where w ~ '[0-9]+x$'
%%
set enable_bitmapscan = off;
select id from kinds where w ~ 'a|(b[^c]d){2}.\d*'
%%
select id from kinds where w !~ '^word1'
%%
set enable_bitmapscan = off;
select id from kinds where w ~* '^word1'
%%
select id from kinds where w !~* 'x'
%%
set enable_bitmapscan = off;
select id from kinds where w ^@ 'word12'
%%
set enable_bitmapscan = off;
select id from kinds where starts_with(w, 'word12')
%%
set enable_bitmapscan = off;
select id from kinds where textlike(w, 'word12%')
%%
set enable_bitmapscan = off;
select id from kinds where d like 'Name 1%'
%%
set enable_bitmapscan = off;
select id from kinds where d like 'Name 12'
%%
set enable_bitmapscan = off;
select id from kinds where d like '%1'
%%
set enable_bitmapscan = off;
select id from kinds where d ~ '^Name 1'
%%
select id from kinds where h like 'h12%'
%%
select id from kinds where h like null
%%
set enable_bitmapscan = off;
select id from kinds where raw like '\x0001'::bytea || '%'::bytea
%%
set enable_bitmapscan = off;
select id from kinds where raw like '\x000105'::bytea
%%
set enable_bitmapscan = off;
select id from kinds where w like h
%%
set enable_bitmapscan = off;
select k.id from kinds k, tiny t where k.w like 'word' || t.x::text || '%'
%%
set enable_bitmapscan = off;
select k.id from kinds k, mid m where k.w like m.t
%%
select k.id from kinds k, mid m where k.w !~ m.t
%%
select id from kinds where net << '10.3.0.0/16'
%%
select id from kinds where net <<= '10.3.12.0/24'
%%
select id from kinds where net >> '10.3.12.5'
%%
select id from kinds where net >>= '10.3.12.0/24'
%%
select id from kinds where net && '10.0.0.0/12'
%%
select id from kinds where '10.3.0.0/16' >> net
%%
select k.id from kinds k, kinds j where k.net << j.net
%%
select k.id from kinds k, kinds j where k.net && j.net and j.id < 100
%%
select k.id from kinds k where exists (select 1 from kinds j where k.net <<= j.net)
%%
select id from kinds where r @> 1000
%%
select id from kinds where r @> int4range(1000, 1003)
%%
select id from kinds where r <@ int4range(1000, 1100)
%%
select id from kinds where r <@ int4range(null, 1100)
%%
select id from kinds where r <@ int4range(1000, null)
%%
select id from kinds where r && int4range(1000, 1100)
%%
select id from kinds where r << int4range(1000, 1100)
%%
select id from kinds where r >> int4range(1000, 1100)
%%
select id from kinds where r &< int4range(1000, 1100)
%%
select id from kinds where r &> int4range(1000, 1100)
%%
select id from kinds where r < int4range(1000, 1100)
%%
select id from kinds where r <= int4range(1000, 1100)
%%
select id from kinds where r > int4range(1000, 1100)
%%
select id from kinds where r >= int4range(1000, 1100)
%%
select id from kinds where r <@ 'empty'
%%
select id from kinds where r @> 'empty'
%%
select id from kinds where int4range(1000, 1003) <@ r
%%
select id from kinds where r -|- int4range(1000, 1100)
%%
select id from kinds where mr @> 1000
%%
select id from kinds where mr @> int4range(1000, 1003)
%%
select id from kinds where mr <@ int4multirange(int4range(1000, 1100), int4range(1200, 1210))
%%
select id from kinds where mr <@ int4range(1000, 1100)
%%
select id from kinds where mr && int4range(1000, 1100)
%%
select id from kinds where mr << int4multirange(int4range(1000, 1100))
%%
select id from kinds where mr &> int4range(1000, 1100)
%%
select id from kinds where mr > int4multirange(int4range(1000, 1100))
%%
select id from kinds where int4range(1000, 1100) && mr
%%
select id from kinds where v @@ 'a1'
%%
select id from kinds where v @@ 'a1 & b6'
%%
select id from kinds where v @@ 'a1 | !c7'
%%
select id from kinds where v @@ 'c1:*'
%%
select id from kinds where v @@ 'zz'
%%
select id from kinds where v @@ 'a1 <-> b1'
%%
select k.id from kinds k, kinds j where k.v @@ (j.w)::tsquery and j.id = 4
%%
select id from kinds where pt <@ box '(5,5),(1,1)'
%%
select id from kinds where pt << point '(5,5)'
%%
select id from kinds where bx && box '(5,5),(1,1)'
%%
select id from kinds where bx = box '(5,5),(1,1)'
%%
select k.id from kinds k, kinds j where k.pt <@ j.bx
