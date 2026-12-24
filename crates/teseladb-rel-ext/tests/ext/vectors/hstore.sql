-- Pairs and keys by chance and what the reference answers for them. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -P null=- -d <a database of the reference> -f hstore.sql > hstore.tsv
create extension if not exists hstore;
select setseed(0.4) \g /dev/null
create temp table words as select '{a,b,c,aa,ab,B,"",ñ,key,"NULL","null","x y","q\"","\\","a=>b","c,d",long key,ñandú}'::text[] as k,
  '{1,0,t,f,true,-1.50,1e5,012,0.,"",NULL,"null","x \"y\"","\\\\",ñ,"a,b=>c",-,.5}'::text[] as v;
create temp table made as select n, floor(random() * 9)::int - 4 as x,
  coalesce((select hstore(array_agg(k[1 + floor(random() * 18 + 0 * (g.n + i))::int]), array_agg(v[1 + floor(random() * 18 + 0 * (g.n + i))::int]))
    from words, generate_series(1, g.n % 7) i), '') as h from generate_series(1, 600) g(n);
select a.h, b.h, k1, k2, a.x, a.h -> k1, a.h ? k1, defined(a.h, k1), a.h ?| ks, a.h ?& ks, a.h -> ks, slice(a.h, ks), a.h - k1, a.h - ks, a.h - b.h,
  a.h || b.h, a.h @> b.h, a.h <@ b.h, (a.h || b.h) @> b.h, %% a.h, %# a.h, akeys(a.h), avals(a.h), hstore_cmp(a.h, b.h), hstore_hash(a.h),
  hstore_hash_extended(a.h, a.x), hstore_to_json(a.h), hstore_to_json_loose(a.h), hstore_to_jsonb(a.h), hstore_to_jsonb_loose(a.h),
  encode(hstore_send(a.h), 'hex')
from made a join made b on b.n = 1 + (a.n * 7) % 600,
  lateral (select coalesce(k[1 + a.n % 18], 'zz') as k1, coalesce(k[1 + (a.n * 5) % 18], 'c') as k2 from words) w,
  lateral (select array[k1, null, k2]) k(ks) order by a.n;
