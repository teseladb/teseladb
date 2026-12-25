-- complain if script is sourced in psql, rather than via CREATE EXTENSION
\echo Use "CREATE EXTENSION tesela_search" to load this file. \quit

CREATE TYPE tesela_query;

CREATE FUNCTION tesela_query_in(cstring) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE STRICT PARALLEL SAFE;

CREATE FUNCTION tesela_query_out(tesela_query) RETURNS cstring
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE STRICT PARALLEL SAFE;

CREATE TYPE tesela_query (
	INPUT = tesela_query_in,
	OUTPUT = tesela_query_out,
	INTERNALLENGTH = VARIABLE,
	STORAGE = extended
);

COMMENT ON TYPE tesela_query IS 'search query';

CREATE FUNCTION tesela_search_handler(internal) RETURNS index_am_handler
	AS 'MODULE_PATHNAME' LANGUAGE C;

CREATE ACCESS METHOD tesela_search TYPE INDEX HANDLER tesela_search_handler;

COMMENT ON ACCESS METHOD tesela_search IS 'full text and value search access method';

CREATE FUNCTION tesela_matches(text, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = text, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (text, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(text, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = text, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (text, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_text_ops
	DEFAULT FOR TYPE text USING tesela_search AS
	OPERATOR 1 @@@ (text, text),
	OPERATOR 2 @@@ (text, tesela_query),
	OPERATOR 5 =;

CREATE FUNCTION tesela_matches(bpchar, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = bpchar, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (bpchar, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(bpchar, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = bpchar, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (bpchar, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_bpchar_ops
	DEFAULT FOR TYPE bpchar USING tesela_search AS
	OPERATOR 1 @@@ (bpchar, text),
	OPERATOR 2 @@@ (bpchar, tesela_query),
	OPERATOR 5 =;

CREATE FUNCTION tesela_matches(jsonb, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = jsonb, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (jsonb, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(jsonb, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = jsonb, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (jsonb, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_jsonb_ops
	DEFAULT FOR TYPE jsonb USING tesela_search AS
	OPERATOR 1 @@@ (jsonb, text),
	OPERATOR 2 @@@ (jsonb, tesela_query);

CREATE FUNCTION tesela_matches(int2, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = int2, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (int2, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(int2, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = int2, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (int2, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_int2_ops
	DEFAULT FOR TYPE int2 USING tesela_search AS
	OPERATOR 1 @@@ (int2, text),
	OPERATOR 2 @@@ (int2, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (int2, int4),
	OPERATOR 4 <= (int2, int4),
	OPERATOR 5 = (int2, int4),
	OPERATOR 6 >= (int2, int4),
	OPERATOR 7 > (int2, int4),
	OPERATOR 3 < (int2, int8),
	OPERATOR 4 <= (int2, int8),
	OPERATOR 5 = (int2, int8),
	OPERATOR 6 >= (int2, int8),
	OPERATOR 7 > (int2, int8);

CREATE FUNCTION tesela_matches(int4, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = int4, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (int4, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(int4, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = int4, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (int4, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_int4_ops
	DEFAULT FOR TYPE int4 USING tesela_search AS
	OPERATOR 1 @@@ (int4, text),
	OPERATOR 2 @@@ (int4, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (int4, int2),
	OPERATOR 4 <= (int4, int2),
	OPERATOR 5 = (int4, int2),
	OPERATOR 6 >= (int4, int2),
	OPERATOR 7 > (int4, int2),
	OPERATOR 3 < (int4, int8),
	OPERATOR 4 <= (int4, int8),
	OPERATOR 5 = (int4, int8),
	OPERATOR 6 >= (int4, int8),
	OPERATOR 7 > (int4, int8);

CREATE FUNCTION tesela_matches(int8, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = int8, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (int8, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(int8, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = int8, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (int8, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_int8_ops
	DEFAULT FOR TYPE int8 USING tesela_search AS
	OPERATOR 1 @@@ (int8, text),
	OPERATOR 2 @@@ (int8, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (int8, int2),
	OPERATOR 4 <= (int8, int2),
	OPERATOR 5 = (int8, int2),
	OPERATOR 6 >= (int8, int2),
	OPERATOR 7 > (int8, int2),
	OPERATOR 3 < (int8, int4),
	OPERATOR 4 <= (int8, int4),
	OPERATOR 5 = (int8, int4),
	OPERATOR 6 >= (int8, int4),
	OPERATOR 7 > (int8, int4);

CREATE FUNCTION tesela_matches(float4, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = float4, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (float4, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(float4, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = float4, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (float4, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_float4_ops
	DEFAULT FOR TYPE float4 USING tesela_search AS
	OPERATOR 1 @@@ (float4, text),
	OPERATOR 2 @@@ (float4, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (float4, float8),
	OPERATOR 4 <= (float4, float8),
	OPERATOR 5 = (float4, float8),
	OPERATOR 6 >= (float4, float8),
	OPERATOR 7 > (float4, float8);

CREATE FUNCTION tesela_matches(float8, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = float8, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (float8, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(float8, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = float8, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (float8, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_float8_ops
	DEFAULT FOR TYPE float8 USING tesela_search AS
	OPERATOR 1 @@@ (float8, text),
	OPERATOR 2 @@@ (float8, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (float8, float4),
	OPERATOR 4 <= (float8, float4),
	OPERATOR 5 = (float8, float4),
	OPERATOR 6 >= (float8, float4),
	OPERATOR 7 > (float8, float4);

CREATE FUNCTION tesela_matches(numeric, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = numeric, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (numeric, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(numeric, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = numeric, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (numeric, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_numeric_ops
	DEFAULT FOR TYPE numeric USING tesela_search AS
	OPERATOR 1 @@@ (numeric, text),
	OPERATOR 2 @@@ (numeric, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >;

CREATE FUNCTION tesela_matches(bool, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = bool, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (bool, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(bool, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = bool, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (bool, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_bool_ops
	DEFAULT FOR TYPE bool USING tesela_search AS
	OPERATOR 1 @@@ (bool, text),
	OPERATOR 2 @@@ (bool, tesela_query),
	OPERATOR 5 =;

CREATE FUNCTION tesela_matches(date, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = date, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (date, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(date, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = date, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (date, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_date_ops
	DEFAULT FOR TYPE date USING tesela_search AS
	OPERATOR 1 @@@ (date, text),
	OPERATOR 2 @@@ (date, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (date, timestamp),
	OPERATOR 4 <= (date, timestamp),
	OPERATOR 5 = (date, timestamp),
	OPERATOR 6 >= (date, timestamp),
	OPERATOR 7 > (date, timestamp);

CREATE FUNCTION tesela_matches(timestamp, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = timestamp, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (timestamp, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(timestamp, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = timestamp, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (timestamp, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_timestamp_ops
	DEFAULT FOR TYPE timestamp USING tesela_search AS
	OPERATOR 1 @@@ (timestamp, text),
	OPERATOR 2 @@@ (timestamp, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >,
	OPERATOR 3 < (timestamp, date),
	OPERATOR 4 <= (timestamp, date),
	OPERATOR 5 = (timestamp, date),
	OPERATOR 6 >= (timestamp, date),
	OPERATOR 7 > (timestamp, date);

CREATE FUNCTION tesela_matches(timestamptz, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = timestamptz, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (timestamptz, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(timestamptz, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = timestamptz, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (timestamptz, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_timestamptz_ops
	DEFAULT FOR TYPE timestamptz USING tesela_search AS
	OPERATOR 1 @@@ (timestamptz, text),
	OPERATOR 2 @@@ (timestamptz, tesela_query),
	OPERATOR 3 <,
	OPERATOR 4 <=,
	OPERATOR 5 =,
	OPERATOR 6 >=,
	OPERATOR 7 >;

CREATE FUNCTION tesela_matches(uuid, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = uuid, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (uuid, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(uuid, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = uuid, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (uuid, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_uuid_ops
	DEFAULT FOR TYPE uuid USING tesela_search AS
	OPERATOR 1 @@@ (uuid, text),
	OPERATOR 2 @@@ (uuid, tesela_query),
	OPERATOR 5 =;

CREATE FUNCTION tesela_matches(anyarray, text) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = anyarray, RIGHTARG = text, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (anyarray, text) IS 'meets a search';

CREATE FUNCTION tesela_matches(anyarray, tesela_query) RETURNS bool
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT LEAKPROOF PARALLEL RESTRICTED COST 1000000;

CREATE OPERATOR @@@ (
	LEFTARG = anyarray, RIGHTARG = tesela_query, FUNCTION = tesela_matches,
	RESTRICT = contsel, JOIN = contjoinsel
);

COMMENT ON OPERATOR @@@ (anyarray, tesela_query) IS 'meets a search';

CREATE OPERATOR CLASS tesela_array_ops
	DEFAULT FOR TYPE anyarray USING tesela_search AS
	OPERATOR 1 @@@ (anyarray, text),
	OPERATOR 2 @@@ (anyarray, tesela_query);

CREATE FUNCTION tesela_parse(query text, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_match(query text, all_terms bool DEFAULT false, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_phrase(query text, slop int DEFAULT 0, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_prefix(prefix text, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_fuzzy(query text, edits int DEFAULT 2, prefix_length int DEFAULT 0, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_more_like(document jsonb) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE STRICT PARALLEL SAFE;

CREATE FUNCTION tesela_term(value text, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_range(lower text, upper text, bounds text DEFAULT '[]', field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_term(value anynonarray, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_range(lower anynonarray, upper anynonarray, bounds text DEFAULT '[]', field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_exists(field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_boolean(must tesela_query[] DEFAULT NULL, should tesela_query[] DEFAULT NULL,
	must_not tesela_query[] DEFAULT NULL, filter tesela_query[] DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_boost(query tesela_query, factor real) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE STRICT PARALLEL SAFE;

CREATE FUNCTION tesela_semantic(query text, nearest int DEFAULT 10, field text DEFAULT NULL) RETURNS tesela_query
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE PARALLEL SAFE;

CREATE FUNCTION tesela_embed(model text, input text, for_query bool DEFAULT false) RETURNS real[]
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT PARALLEL RESTRICTED COST 10000;

CREATE FUNCTION tesela_rerank(model text, query text, document text) RETURNS double precision
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT PARALLEL RESTRICTED COST 100000;

CREATE FUNCTION tesela_rrf(VARIADIC ranks bigint[]) RETURNS double precision
	AS 'MODULE_PATHNAME' LANGUAGE C IMMUTABLE STRICT PARALLEL SAFE;

CREATE FUNCTION tesela_score(found record) RETURNS real
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT PARALLEL RESTRICTED;

CREATE FUNCTION tesela_highlight(found record, field text, start text DEFAULT '<b>', stop text DEFAULT '</b>',
	fragments int DEFAULT 5) RETURNS text[]
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE STRICT PARALLEL RESTRICTED;

CREATE FUNCTION tesela_facets_step(internal, record, jsonb) RETURNS internal
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE PARALLEL RESTRICTED;

CREATE FUNCTION tesela_facets_end(internal) RETURNS jsonb
	AS 'MODULE_PATHNAME' LANGUAGE C STABLE PARALLEL RESTRICTED;

CREATE AGGREGATE tesela_facets(found record, facets jsonb) (
	SFUNC = tesela_facets_step,
	STYPE = internal,
	FINALFUNC = tesela_facets_end,
	PARALLEL = RESTRICTED
);
