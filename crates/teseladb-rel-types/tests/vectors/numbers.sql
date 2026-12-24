insert into pool select 'bool', unnest(array['t', 'f']);
insert into pool select 'int2', unnest(array['0', '1', '-1', '2', '7', '-13', '100', '255', '32767', '-32768', '15', '16']);
insert into pool select 'int4', unnest(array['0', '1', '-1', '2', '3', '7', '-13', '31', '32', '100', '46341', '65535',
  '2147483647', '-2147483648', '-2147483647', '16777217']);
insert into pool select 'int8', unnest(array['0', '1', '-1', '2', '5', '-13', '64', '1000', '2147483648', '-2147483649',
  '3037000500', '9223372036854775807', '-9223372036854775808', '4567890123456789', '9007199254740993']);
insert into pool select 'float4', unnest(array['0', '-0', '1', '-1', '0.5', '1.5', '2.5', '-34.84', '1004.3', '1.2345679e+20',
  '1.1754944e-38', '3.4028235e38', '1e-45', 'NaN', 'Infinity', '-Infinity', '32767.6', '2147483648', '7']);
insert into pool select 'float8', unnest(array['0', '-0', '1', '-1', '0.5', '-0.5', '0.25', '1.5', '2.5', '3', '-34.84',
  '1004.3', '1.2345678901234e+200', '1e-200', '2.2250738585072014e-308', '1.7976931348623157e308', '5e-324', 'NaN',
  'Infinity', '-Infinity', '30', '45', '60', '90', '135', '180', '270', '-300', '1e15', '1e-5', '0.1', '170.5', '-1000.5',
  '32767.6', '9223372036854775807']);
insert into pool select 'numeric', unnest(array['0', '0.00', '1', '-1', '1.0', '0.5', '-0.5', '2', '3', '10', '1.5', '-2.5',
  '34338492.215397047', '-83028485', '74881', '-24926804.045047420', '7799461.4119', '16397.038491', '93901.57763026',
  '1e-20', '1.234e-150', '9.999e130', '4769999999999999999999999999999.99', '0.9999999999999999999999', '32767.5',
  '99999999999999999999', '2147483647.4', '-9223372036854775808.4', 'NaN', 'Infinity', '-Infinity', '12345678901234567890.123',
  '0.0001', '10000', '100000000', '1000000000000000000000', '-0.00000001']);
insert into pool select 'text', unnest(array['', ' ', '0', '1', '-1', ' 42 ', '+7', '0x1F', '0b101', '0o17', '1_000', '1__0', '_1',
  '32768', '2147483648', '9223372036854775808', '-9223372036854775809', '1.5', '-1.5e3', '1e400', '1e-400', 'nan', 'inf',
  '-Infinity', 'infinit', 'abc', '1 2', '.5', '5.', '.', '1e', '0x', '1e5', '1.5e-3', '1_0.0_1', 't', 'ye', 'off', 'o', 'on']);
insert into pool select 'cstring', value from pool where type = 'text'::regtype;
select choose(40, '{numeric}', '{int2,int4,int8,float4,float8,bool}', '^numeric(typmodout|_support|typmodin)$|_random$');
select choose(25, '{float4,float8}', '{int2,int4,int8,bool}', '_random$|^drandom');
select choose(20, '{int2,int4,int8}', '{bool}', '^(xid|date|time|cash|bit|inet|pg_|tid|void|enum|oid|cid|has_|array)|random|_xid|_date');
insert into special select 'numeric', 2, ((p << 16) | (s & 2047)) + 4
  from unnest(array[1, 5, 10, 38, 1000]) p, unnest(array[0, 2, 5, -3, 20]) s;
insert into special select 'float8_to_char', 2, '9';
select draw();
-- The functions that read and write each type.
insert into chosen select oid, 45 from pg_proc where proname in ('int2in', 'int4in', 'int8in', 'float4in', 'float8in', 'boolin');
select draw();
insert into chosen select oid, 45 from pg_proc where proname = 'numeric_in';
insert into special select 'numeric_in', 2, '0';
insert into special select 'numeric_in', 3, unnest(array['-1', '-1', '327686', '655364']);
select draw();
insert into chosen select oid, 20 from pg_proc where proname in ('float4out', 'float8out');
select draw('extra_float_digits=0');
insert into chosen select oid, 20 from pg_proc where proname in ('float4out', 'float8out');
select draw('extra_float_digits=-7');
-- Numbers of any size.
delete from pool where type = 'numeric'::regtype;
insert into pool
  select 'numeric', (case when random() < 0.4 then '-' else '' end) || round((random() * 10 ^ (random() * 12))::numeric, (random() * 9)::int)
    || case when random() < 0.4 then lpad((random() * 1e9)::int::text, 9, '0') else '' end
  from generate_series(1, 150);
insert into chosen select oid, 60 from pg_proc
  where prosrc in ('numeric_add', 'numeric_sub', 'numeric_mul', 'numeric_div', 'numeric_mod', 'numeric_div_trunc', 'numeric_sqrt',
    'numeric_exp', 'numeric_ln', 'numeric_log', 'numeric_power', 'numeric_gcd', 'numeric_lcm', 'numeric_float8', 'numeric_out_sci');
select draw();
