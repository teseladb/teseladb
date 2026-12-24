-- Words made of the pieces the rules look at, and what the reference answers for each. How to make the vectors again:
--   psql -X -q -A -t -F $'\t' -d <a database of the reference> -f fuzzystrmatch.sql > fuzzystrmatch.tsv
create extension if not exists fuzzystrmatch;
select setseed(0.38) \g /dev/null
with pieces as (
  select array_agg(p) as p from unnest(string_to_array(
    'a,e,i,o,u,y,ae,b,bb,mb,umb,c,cc,cch,ch,chae,charac,chor,chia,ck,cg,cq,cz,cs,cia,cio,ci,ce,cy,caesar,d,dg,dge,dt,dd,f,ff,g,'
    'gg,gh,ghi,gn,gned,ges,ger,gy,gli,get,ggi,h,j,jj,jose,k,kk,kn,l,ll,illo,alle,as,os,m,mm,n,nn,p,pp,ph,pb,pn,ps,q,qq,r,rr,ier,'
    'rs,rz,s,ss,sh,sheim,sholm,sc,sch,schw,school,schen,sio,sia,sian,isl,ysl,sugar,sz,szcz,st,sd,shd,t,tt,th,tth,thom,tion,tia,'
    'tch,ts,tz,tsch,ttz,v,vv,w,wh,wr,wicz,witz,ewski,owsky,x,xx,eaux,eau,z,zz,zh,zo,zi,zd,zdz,zhdzh,mac c,mc,van ,von ,san ,ue,'
    'ui,ai,au,eu,ia,orches,archit,bacher,uccee,ie,mei,ñ,ç,é,ü,ß,ą,Ę,ț,Ţ,ж,Ꭓ,'' ,-,5,.', ',')) p),
words as materialized (
  select n, case n % 3 when 0 then upper(w) when 1 then w else initcap(w) end as w
  from pieces, generate_series(1, 2500) n,
    lateral (select string_agg(p[1 + floor(random() * array_length(p, 1) + 0 * (n + i))::int], '' order by i) as w
      from generate_series(1, 1 + n % 5) i) x)
select a.w, soundex(a.w), metaphone(a.w, 1 + a.n % 12), dmetaphone(a.w), dmetaphone_alt(a.w),
  coalesce(daitch_mokotoff(a.w)::text, '-'), b.w, difference(a.w, b.w), levenshtein(a.w, b.w),
  levenshtein(a.w, b.w, a.n % 4, b.n % 3, a.n % 7), levenshtein_less_equal(a.w, b.w, a.n % 9 - 1),
  levenshtein_less_equal(a.w, b.w, a.n % 4, b.n % 3, a.n % 7, a.n % 9 - 1), a.n
from words a join words b on b.n = 1 + (a.n * 7) % 2500 order by a.n;
