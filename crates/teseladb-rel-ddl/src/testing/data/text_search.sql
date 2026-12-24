\role g_t
grant usage on schema lane to g_t;
CREATE TEXT SEARCH DICTIONARY ispell (
                        Template=ispell,
                        DictFile=ispell_sample,
                        AffFile=ispell_sample
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('ispell', 'skies');
SELECT ts_lexize('ispell', 'bookings');
SELECT ts_lexize('ispell', 'booking');
SELECT ts_lexize('ispell', 'foot');
SELECT ts_lexize('ispell', 'foots');
SELECT ts_lexize('ispell', 'rebookings');
SELECT ts_lexize('ispell', 'rebooking');
SELECT ts_lexize('ispell', 'rebook');
SELECT ts_lexize('ispell', 'unbookings');
SELECT ts_lexize('ispell', 'unbooking');
SELECT ts_lexize('ispell', 'unbook');
SELECT ts_lexize('ispell', 'footklubber');
SELECT ts_lexize('ispell', 'footballklubber');
SELECT ts_lexize('ispell', 'ballyklubber');
SELECT ts_lexize('ispell', 'footballyklubber');
CREATE TEXT SEARCH DICTIONARY hunspell (
                        Template=ispell,
                        DictFile=ispell_sample,
                        AffFile=hunspell_sample
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('hunspell', 'skies');
SELECT ts_lexize('hunspell', 'bookings');
SELECT ts_lexize('hunspell', 'booking');
SELECT ts_lexize('hunspell', 'foot');
SELECT ts_lexize('hunspell', 'foots');
SELECT ts_lexize('hunspell', 'rebookings');
SELECT ts_lexize('hunspell', 'rebooking');
SELECT ts_lexize('hunspell', 'rebook');
SELECT ts_lexize('hunspell', 'unbookings');
SELECT ts_lexize('hunspell', 'unbooking');
SELECT ts_lexize('hunspell', 'unbook');
SELECT ts_lexize('hunspell', 'footklubber');
SELECT ts_lexize('hunspell', 'footballklubber');
SELECT ts_lexize('hunspell', 'ballyklubber');
SELECT ts_lexize('hunspell', 'footballyklubber');
CREATE TEXT SEARCH DICTIONARY hunspell_long (
                        Template=ispell,
                        DictFile=hunspell_sample_long,
                        AffFile=hunspell_sample_long
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('hunspell_long', 'skies');
SELECT ts_lexize('hunspell_long', 'bookings');
SELECT ts_lexize('hunspell_long', 'booking');
SELECT ts_lexize('hunspell_long', 'foot');
SELECT ts_lexize('hunspell_long', 'foots');
SELECT ts_lexize('hunspell_long', 'rebookings');
SELECT ts_lexize('hunspell_long', 'rebooking');
SELECT ts_lexize('hunspell_long', 'rebook');
SELECT ts_lexize('hunspell_long', 'unbookings');
SELECT ts_lexize('hunspell_long', 'unbooking');
SELECT ts_lexize('hunspell_long', 'unbook');
SELECT ts_lexize('hunspell_long', 'booked');
SELECT ts_lexize('hunspell_long', 'footklubber');
SELECT ts_lexize('hunspell_long', 'footballklubber');
SELECT ts_lexize('hunspell_long', 'ballyklubber');
SELECT ts_lexize('hunspell_long', 'ballsklubber');
SELECT ts_lexize('hunspell_long', 'footballyklubber');
SELECT ts_lexize('hunspell_long', 'ex-machina');
CREATE TEXT SEARCH DICTIONARY hunspell_num (
                        Template=ispell,
                        DictFile=hunspell_sample_num,
                        AffFile=hunspell_sample_num
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('hunspell_num', 'skies');
SELECT ts_lexize('hunspell_num', 'sk');
SELECT ts_lexize('hunspell_num', 'bookings');
SELECT ts_lexize('hunspell_num', 'booking');
SELECT ts_lexize('hunspell_num', 'foot');
SELECT ts_lexize('hunspell_num', 'foots');
SELECT ts_lexize('hunspell_num', 'rebookings');
SELECT ts_lexize('hunspell_num', 'rebooking');
SELECT ts_lexize('hunspell_num', 'rebook');
SELECT ts_lexize('hunspell_num', 'unbookings');
SELECT ts_lexize('hunspell_num', 'unbooking');
SELECT ts_lexize('hunspell_num', 'unbook');
SELECT ts_lexize('hunspell_num', 'booked');
SELECT ts_lexize('hunspell_num', 'footklubber');
SELECT ts_lexize('hunspell_num', 'footballklubber');
SELECT ts_lexize('hunspell_num', 'ballyklubber');
SELECT ts_lexize('hunspell_num', 'footballyklubber');
CREATE TEXT SEARCH DICTIONARY hunspell_err (
						Template=ispell,
						DictFile=ispell_sample,
						AffFile=hunspell_sample_long
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH DICTIONARY hunspell_err (
						Template=ispell,
						DictFile=ispell_sample,
						AffFile=hunspell_sample_num
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH DICTIONARY hunspell_invalid_1 (
						Template=ispell,
						DictFile=hunspell_sample_long,
						AffFile=ispell_sample
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH DICTIONARY hunspell_invalid_2 (
						Template=ispell,
						DictFile=hunspell_sample_long,
						AffFile=hunspell_sample_num
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH DICTIONARY hunspell_invalid_3 (
						Template=ispell,
						DictFile=hunspell_sample_num,
						AffFile=ispell_sample
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH DICTIONARY hunspell_err (
						Template=ispell,
						DictFile=hunspell_sample_num,
						AffFile=hunspell_sample_long
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH DICTIONARY synonym (
						Template=synonym,
						Synonyms=synonym_sample
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('synonym', 'GoGlE');
SELECT ts_lexize('synonym', 'Gogle');
SELECT ts_lexize('synonym', 'indices');
SELECT dictinitoption FROM pg_ts_dict WHERE dictname = 'synonym';
ALTER TEXT SEARCH DICTIONARY synonym (CaseSensitive = 1);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('synonym', 'GoGlE');
SELECT dictinitoption FROM pg_ts_dict WHERE dictname = 'synonym';
ALTER TEXT SEARCH DICTIONARY synonym (CaseSensitive = 2);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
ALTER TEXT SEARCH DICTIONARY synonym (CaseSensitive = off);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('synonym', 'GoGlE');
SELECT dictinitoption FROM pg_ts_dict WHERE dictname = 'synonym';
CREATE TEXT SEARCH DICTIONARY thesaurus (
                        Template=thesaurus,
						DictFile=thesaurus_sample,
						Dictionary=english_stem
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
SELECT ts_lexize('thesaurus', 'one');
CREATE TEXT SEARCH CONFIGURATION ispell_tst (
						COPY=english
);
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'ispell_tst' order by 2, 3;
ALTER TEXT SEARCH CONFIGURATION ispell_tst ALTER MAPPING FOR
	word, numword, asciiword, hword, numhword, asciihword, hword_part, hword_numpart, hword_asciipart
	WITH ispell, english_stem;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'ispell_tst' order by 2, 3;
SELECT to_tsvector('ispell_tst', 'Booking the skies after rebookings for footballklubber from a foot');
SELECT to_tsquery('ispell_tst', 'footballklubber');
SELECT to_tsquery('ispell_tst', 'footballyklubber:b & rebookings:A & sky');
CREATE TEXT SEARCH CONFIGURATION hunspell_tst (
						COPY=ispell_tst
);
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'hunspell_tst' order by 2, 3;
ALTER TEXT SEARCH CONFIGURATION hunspell_tst ALTER MAPPING
	REPLACE ispell WITH hunspell;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'hunspell_tst' order by 2, 3;
SELECT to_tsvector('hunspell_tst', 'Booking the skies after rebookings for footballklubber from a foot');
SELECT to_tsquery('hunspell_tst', 'footballklubber');
SELECT to_tsquery('hunspell_tst', 'footballyklubber:b & rebookings:A & sky');
SELECT to_tsquery('hunspell_tst', 'footballyklubber:b <-> sky');
SELECT phraseto_tsquery('hunspell_tst', 'footballyklubber sky');
ALTER TEXT SEARCH CONFIGURATION hunspell_tst ALTER MAPPING
	REPLACE hunspell WITH hunspell_long;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'hunspell_tst' order by 2, 3;
SELECT to_tsvector('hunspell_tst', 'Booking the skies after rebookings for footballklubber from a foot');
SELECT to_tsquery('hunspell_tst', 'footballklubber');
SELECT to_tsquery('hunspell_tst', 'footballyklubber:b & rebookings:A & sky');
ALTER TEXT SEARCH CONFIGURATION hunspell_tst ALTER MAPPING
	REPLACE hunspell_long WITH hunspell_num;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'hunspell_tst' order by 2, 3;
SELECT to_tsvector('hunspell_tst', 'Booking the skies after rebookings for footballklubber from a foot');
SELECT to_tsquery('hunspell_tst', 'footballklubber');
SELECT to_tsquery('hunspell_tst', 'footballyklubber:b & rebookings:A & sky');
CREATE TEXT SEARCH CONFIGURATION synonym_tst (
						COPY=english
);
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'synonym_tst' order by 2, 3;
ALTER TEXT SEARCH CONFIGURATION synonym_tst ALTER MAPPING FOR
	asciiword, hword_asciipart, asciihword
	WITH synonym, english_stem;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'synonym_tst' order by 2, 3;
SELECT to_tsvector('synonym_tst', 'Gogle is often called as gogle or googl and has indices');
SELECT to_tsvector('synonym_tst', 'Most common mistake is to write Gogle instead of Google');
SELECT to_tsvector('synonym_tst', 'Indexes or indices - Which is right plural form of index?');
SELECT to_tsquery('synonym_tst', 'Index & indices');
-- see thesaurus_sample.ths to understand 'odd' resulting tsvector
CREATE TEXT SEARCH CONFIGURATION thesaurus_tst (
						COPY=synonym_tst
);
ALTER TEXT SEARCH CONFIGURATION thesaurus_tst ALTER MAPPING FOR
	asciiword, hword_asciipart, asciihword
	WITH synonym, thesaurus, english_stem;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'thesaurus_tst' order by 2, 3;
SELECT to_tsvector('thesaurus_tst', 'one gogle one two one two three one');
SELECT to_tsvector('thesaurus_tst', 'Supernovae star is very new star and usually called supernovae (abbreviation SN)');
SELECT to_tsvector('thesaurus_tst', 'Booking tickets is looking like a booking a tickets');
CREATE TEXT SEARCH DICTIONARY tsdict_case
(
	Template = ispell,
	"DictFile" = ispell_sample,
	"AffFile" = ispell_sample
);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
CREATE TEXT SEARCH CONFIGURATION dummy_tst (COPY=english);
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'dummy_tst' order by 2, 3;
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  ALTER MAPPING FOR word, word WITH ispell;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'dummy_tst' order by 2, 3;
-- Not a token supported by the configuration's parser, fails.
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  DROP MAPPING FOR not_a_token, not_a_token;
-- Not a token supported by the configuration's parser, fails even
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  DROP MAPPING IF EXISTS FOR not_a_token, not_a_token;
-- Token supported by the configuration's parser, succeeds.
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  DROP MAPPING FOR word, word;
-- No mapping for token supported by the configuration's parser, fails.
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  DROP MAPPING FOR word;
-- Token supported by the configuration's parser, cannot be found,
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  DROP MAPPING IF EXISTS FOR word, word;
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  ADD MAPPING FOR word, word WITH ispell;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'dummy_tst' order by 2, 3;
-- Not a token supported by the configuration's parser, fails.
ALTER TEXT SEARCH CONFIGURATION dummy_tst
  ADD MAPPING FOR not_a_token WITH ispell;
DROP TEXT SEARCH CONFIGURATION dummy_tst;
select cfgname, (select prsname from pg_ts_parser where oid = cfgparser) from pg_ts_config where cfgnamespace = 'lane'::regnamespace order by 1;
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
select count(*) from pg_depend where classid = 'pg_ts_config'::regclass and objid = (select oid from pg_ts_config where cfgname = 'hunspell_tst');
select count(*) from pg_depend where classid = 'pg_ts_dict'::regclass and objid = (select oid from pg_ts_dict where dictname = 'ispell');
create text search configuration c1 (parser = "default");
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'c1' order by 2, 3;
select count(*) from pg_depend where classid = 'pg_ts_config'::regclass and objid = (select oid from pg_ts_config where cfgname = 'c1');
create text search configuration c1 (parser = "default");
create text search configuration c2 (parser = "default", copy = english);
create text search configuration c2 (nope = 1);
create text search configuration c2 (copy = nope);
create text search configuration c2 (parser = nope);
create text search configuration lane.c2 (copy = pg_catalog.simple);
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'c2' order by 2, 3;
create text search configuration nope.c2 (copy = pg_catalog.simple);
alter text search configuration nope add mapping for word with simple;
alter text search configuration c1 add mapping for word, asciiword with nope;
alter text search configuration c1 add mapping for word, asciiword with simple, english_stem, simple;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'c1' order by 2, 3;
alter text search configuration c1 add mapping for word with simple;
alter text search configuration c1 alter mapping for word replace simple with ispell;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'c1' order by 2, 3;
alter text search configuration c1 alter mapping replace simple with ispell;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'c1' order by 2, 3;
select count(*) from pg_depend where classid = 'pg_ts_config'::regclass and objid = (select oid from pg_ts_config where cfgname = 'c1');
create text search configuration c3 ();
create text search dictionary d1 ();
create text search dictionary d1 (dictfile = x);
create text search dictionary d1 (template = nope);
create text search dictionary d1 (template = simple, nope = 1);
create text search dictionary d1 (template = simple, accept = false, stopwords = 'english');
create text search dictionary d1 (template = simple);
create text search dictionary d2 (template = simple, accept = 1);
create text search dictionary d3 (template = simple, accept = 'true');
create text search dictionary d4 (template = simple, accept = 7);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
alter text search dictionary d1 (accept);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
alter text search dictionary d1 (accept = off, stopwords);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
alter text search dictionary d1 (template = simple);
alter text search dictionary nope (accept = off);
alter text search dictionary d1 (stopwords = 'a\b''c');
alter text search dictionary d1 (accept);
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
create text search template t1 (init = dsimple_init, lexize = dsimple_lexize);
create text search template t1 (lexize = dsimple_lexize);
create text search template t2 (init = dsimple_init);
create text search template t2 (init = int4pl, lexize = dsimple_lexize);
create text search template t2 (init = dsimple_init, lexize = nope);
create text search template t2 (init = ts_typanalyze, lexize = dsimple_lexize);
create text search template t2 ("Init" = dsimple_init, lexize = dsimple_lexize);
create text search template t3 (lexize = dsimple_lexize);
create text search dictionary d5 (template = t3, a = 1);
create text search dictionary d5 (template = t3);
create text search dictionary d6 (template = t1, accept = no, stopwords = english);
create text search dictionary d6 (template = t1, accept = false, stopwords = english);
select tmplname, tmplinit::regproc, tmpllexize::regproc from pg_ts_template where tmplnamespace = 'lane'::regnamespace order by 1;
select count(*) from pg_depend where classid = 'pg_ts_template'::regclass and objid = (select oid from pg_ts_template where tmplname = 't1');
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
select ts_lexize('d6', 'the'), ts_lexize('d6', 'YeS');
create text search parser p1 (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype, headline = prsd_headline);
create text search parser p1 (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype);
create text search parser p2 (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype);
create text search parser p3 (start = prsd_start, gettoken = prsd_nexttoken, end = prsd_end);
create text search parser p3 (start = prsd_start, gettoken = prsd_nexttoken, lextypes = prsd_lextype);
create text search parser p3 (start = prsd_start, lextypes = prsd_lextype, end = prsd_end);
create text search parser p3 (gettoken = prsd_nexttoken, end = prsd_end, lextypes = prsd_lextype);
create text search parser p3 (start = prsd_end);
create text search parser p3 ("Start" = prsd_start);
create text search parser p3 (end = prsd_lextype);
select prsname, prsstart::regproc, prstoken::regproc, prsend::regproc, prsheadline::regproc, prslextype::regproc from pg_ts_parser where prsnamespace = 'lane'::regnamespace order by 1;
select count(*) from pg_depend where classid = 'pg_ts_parser'::regclass and objid = (select oid from pg_ts_parser where prsname = 'p1');
create text search configuration c4 (parser = p2);
alter text search configuration c4 add mapping for word with d6;
select to_tsvector('c4', 'Énorme the word');
drop text search parser p2;
drop text search dictionary d6;
drop text search template t1;
comment on text search configuration c4 is 'four';
select description from pg_description where classoid = 'pg_ts_config'::regclass and objoid = (select oid from pg_ts_config where cfgname = 'c4');
\as g_t
create text search dictionary e1 (template = simple);
create text search configuration e1 (copy = simple);
create text search parser e1 (start = prsd_start);
create text search template e1 (lexize = dsimple_lexize);
alter text search dictionary d6 (accept = true);
alter text search configuration c4 drop mapping for word;
\as
alter text search dictionary d6 rename to d7;
alter text search dictionary d7 owner to g_t;
alter text search configuration c4 owner to g_t;
alter text search configuration c4 rename to c5;
alter text search template t1 rename to t4;
alter text search parser p2 rename to p4;
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
select cfgname, (select prsname from pg_ts_parser where oid = cfgparser) from pg_ts_config where cfgnamespace = 'lane'::regnamespace order by 1;
select tmplname, tmplinit::regproc, tmpllexize::regproc from pg_ts_template where tmplnamespace = 'lane'::regnamespace order by 1;
select prsname, prsstart::regproc, prstoken::regproc, prsend::regproc, prsheadline::regproc, prslextype::regproc from pg_ts_parser where prsnamespace = 'lane'::regnamespace order by 1;
alter text search dictionary d7 set schema pg_catalog;
alter text search dictionary d7 set schema public;
select dictname, dictowner = (select oid from pg_authid where rolname = current_user) as own, dicttemplate::text = (select oid::text from pg_ts_template where oid = dicttemplate) as t, (select tmplname from pg_ts_template where oid = dicttemplate), dictinitoption from pg_ts_dict where dictnamespace = 'lane'::regnamespace order by 1;
drop text search template t4 cascade;
select c.cfgname, m.maptokentype, m.mapseqno, d.dictname from pg_ts_config_map m join pg_ts_config c on c.oid = m.mapcfg join pg_ts_dict d on d.oid = m.mapdict where c.cfgnamespace = 'lane'::regnamespace and c.cfgname = 'c5' order by 2, 3;
drop text search configuration c5;
select count(*) from pg_ts_config_map where mapcfg not in (select oid from pg_ts_config);
drop text search parser p4, p1;
drop text search configuration if exists c5;
select cfgname, (select prsname from pg_ts_parser where oid = cfgparser) from pg_ts_config where cfgnamespace = 'lane'::regnamespace order by 1;
select prsname, prsstart::regproc, prstoken::regproc, prsend::regproc, prsheadline::regproc, prslextype::regproc from pg_ts_parser where prsnamespace = 'lane'::regnamespace order by 1;
