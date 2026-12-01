//! The constructors of the functions (025 FR-012): the default of each function is the function its constructor
//! makes, with the same signature and name, and the helpers every accumulator shares start empty.

use std::rc::Rc;

use teseladb_columns::array::{ArrayRef, Int64Array};
use teseladb_sqlfn::aggregate::common::noop_accumulator::NoopAccumulator;
use teseladb_sqlfn::aggregate::common::tdigest::{Centroid, DEFAULT_MAX_SIZE, TDigest};
use teseladb_sqlfn::scalar;
use teseladb_sqlfn::scalar::datetime::now::NowFunc;
use teseladb_sqlfn::scalar::datetime::to_timestamp::{
    ToTimestampFunc, ToTimestampMicrosFunc, ToTimestampMillisFunc, ToTimestampNanosFunc,
    ToTimestampSecondsFunc,
};
use teseladb_sqlplan::common::config::ConfigOptions;
use teseladb_sqlplan::common::{Result, ScalarValue};
// The functions of arrays that take a lambda are higher order functions; the rest are scalar ones.
use teseladb_sqlplan::expr::{Accumulator, HigherOrderUDFImpl, ScalarUDFImpl};

/// Asserts that the default of `$kind` is what its constructor makes, and that it has a name.
macro_rules! same_as_new {
    ($kind:path) => {{
        let made = <$kind>::default();
        assert_eq!(made, <$kind>::new(), "{}", stringify!($kind));
        assert!(!made.name().is_empty(), "{} has a name", stringify!($kind));
        assert_eq!(made.signature(), <$kind>::new().signature());
    }};
}

#[test]
fn the_default_of_each_scalar_function_is_what_its_constructor_makes() {
    same_as_new!(scalar::math::round::RoundFunc);
    same_as_new!(scalar::nested::array_has::ArrayHas);
    same_as_new!(scalar::nested::array_has::ArrayHasAll);
    same_as_new!(scalar::nested::array_has::ArrayHasAny);
    same_as_new!(scalar::datetime::date_trunc::DateTruncFunc);
    same_as_new!(scalar::string::split_part::SplitPartFunc);
    same_as_new!(scalar::unicode::substrindex::SubstrIndexFunc);
    same_as_new!(scalar::regex::regexpcount::RegexpCountFunc);
    same_as_new!(scalar::datetime::date_bin::DateBinFunc);
    same_as_new!(scalar::math::log::LogFunc);
    same_as_new!(scalar::nested::string::ArrayToString);
    same_as_new!(scalar::nested::string::StringToArray);
    same_as_new!(scalar::regex::regexpreplace::RegexpReplaceFunc);
    same_as_new!(scalar::nested::position::ArrayPosition);
    same_as_new!(scalar::nested::position::ArrayPositions);
    same_as_new!(scalar::core::getfield::GetFieldFunc);
    same_as_new!(scalar::math::iszero::IsZeroFunc);
    same_as_new!(scalar::math::trunc::TruncFunc);
    same_as_new!(scalar::nested::map::MapFunc);
    same_as_new!(scalar::nested::range::Range);
    same_as_new!(scalar::core::overlay::OverlayFunc);
    same_as_new!(scalar::datetime::date_part::DatePartFunc);
    same_as_new!(scalar::math::gcd::GcdFunc);
    same_as_new!(scalar::nested::resize::ArrayResize);
    same_as_new!(scalar::nested::extract::ArrayElement);
    same_as_new!(scalar::nested::sort::ArraySort);
    same_as_new!(scalar::nested::concat::ArrayAppend);
    same_as_new!(scalar::nested::concat::ArrayPrepend);
    same_as_new!(scalar::nested::concat::ArrayConcat);
    same_as_new!(scalar::nested::set_ops::ArrayUnion);
    same_as_new!(scalar::nested::set_ops::ArrayIntersect);
    same_as_new!(scalar::nested::set_ops::ArrayDistinct);
    same_as_new!(scalar::string::replace::ReplaceFunc);
    same_as_new!(scalar::datetime::to_char::ToCharFunc);
    same_as_new!(scalar::nested::replace::ArrayReplace);
    same_as_new!(scalar::regex::regexpinstr::RegexpInstrFunc);
    same_as_new!(scalar::regex::regexplike::RegexpLikeFunc);
    same_as_new!(scalar::regex::regexpmatch::RegexpMatchFunc);
    same_as_new!(scalar::string::concat_ws::ConcatWsFunc);
    same_as_new!(scalar::string::levenshtein::LevenshteinFunc);
    same_as_new!(scalar::unicode::find_in_set::FindInSetFunc);
    same_as_new!(scalar::datetime::to_unixtime::ToUnixtimeFunc);
    same_as_new!(scalar::nested::distance::ArrayDistance);
    same_as_new!(scalar::nested::remove::ArrayRemove);
    same_as_new!(scalar::nested::remove::ArrayRemoveN);
    same_as_new!(scalar::nested::remove::ArrayRemoveAll);
    same_as_new!(scalar::unicode::strpos::StrposFunc);
    same_as_new!(scalar::core::arrow_metadata::ArrowMetadataFunc);
    same_as_new!(scalar::core::greatest::GreatestFunc);
    same_as_new!(scalar::core::least::LeastFunc);
    same_as_new!(scalar::core::union_extract::UnionExtractFunc);
    same_as_new!(scalar::encoding::inner::EncodeFunc);
    same_as_new!(scalar::encoding::inner::DecodeFunc);
    same_as_new!(scalar::math::abs::AbsFunc);
    same_as_new!(scalar::string::concat::ConcatFunc);
    same_as_new!(scalar::core::coalesce::CoalesceFunc);
    same_as_new!(scalar::math::lcm::LcmFunc);
    same_as_new!(scalar::math::power::PowerFunc);
    same_as_new!(scalar::nested::array_any_match::ArrayAnyMatch);
    same_as_new!(scalar::nested::array_transform::ArrayTransform);
    same_as_new!(scalar::nested::arrays_zip::ArraysZip);
    same_as_new!(scalar::string::ascii::AsciiFunc);
    same_as_new!(scalar::string::contains::ContainsFunc);
    same_as_new!(scalar::string::repeat::RepeatFunc);
    same_as_new!(scalar::string::starts_with::StartsWithFunc);
    same_as_new!(scalar::unicode::substr::SubstrFunc);
    same_as_new!(scalar::core::named_struct::NamedStructFunc);
    same_as_new!(scalar::datetime::current_time::CurrentTimeFunc);
    same_as_new!(scalar::datetime::make_time::MakeTimeFunc);
    same_as_new!(scalar::datetime::to_date::ToDateFunc);
    same_as_new!(scalar::datetime::to_local_time::ToLocalTimeFunc);
    same_as_new!(scalar::datetime::to_time::ToTimeFunc);
    same_as_new!(scalar::math::floor::FloorFunc);
    same_as_new!(scalar::nested::min_max::ArrayMax);
    same_as_new!(scalar::string::chr::ChrFunc);
    same_as_new!(scalar::unicode::initcap::InitcapFunc);
    same_as_new!(scalar::core::arrow_try_cast::ArrowTryCastFunc);
    same_as_new!(scalar::core::cast_by_type_name::ArrowCastFunc);
    same_as_new!(scalar::core::union_tag::UnionTagFunc);
    same_as_new!(scalar::datetime::current_date::CurrentDateFunc);
    same_as_new!(scalar::datetime::make_date::MakeDateFunc);
    same_as_new!(scalar::math::ceil::CeilFunc);
    same_as_new!(scalar::nested::array_filter::ArrayFilter);
    same_as_new!(scalar::nested::array_first::ArrayFirst);
    same_as_new!(scalar::nested::cosine_distance::CosineDistance);
    same_as_new!(scalar::nested::length::ArrayLength);
    same_as_new!(scalar::nested::repeat::ArrayRepeat);
    same_as_new!(scalar::string::ends_with::EndsWithFunc);
    same_as_new!(scalar::unicode::character_length::CharacterLengthFunc);
    same_as_new!(scalar::unicode::translate::TranslateFunc);
    same_as_new!(scalar::core::nvl2::NVL2Func);
    same_as_new!(scalar::core::r#struct::StructFunc);
    same_as_new!(scalar::datetime::timezone::TimezoneFunc);
    same_as_new!(scalar::nested::inner_product::InnerProduct);
    same_as_new!(scalar::core::arrow_field::ArrowFieldFunc);
    same_as_new!(scalar::core::cast_to_type::CastToTypeFunc);
    same_as_new!(scalar::core::file_row_index::FileRowIndexFunc);
    same_as_new!(scalar::core::input_file_name::InputFileNameFunc);
    same_as_new!(scalar::core::nvl::NVLFunc);
    same_as_new!(scalar::core::try_cast_to_type::TryCastToTypeFunc);
    same_as_new!(scalar::core::version::VersionFunc);
    same_as_new!(scalar::core::with_metadata::WithMetadataFunc);
    same_as_new!(scalar::crypto::md5::Md5Func);
    same_as_new!(scalar::math::signum::SignumFunc);
    same_as_new!(scalar::nested::cardinality::Cardinality);
    same_as_new!(scalar::nested::empty::ArrayEmpty);
    same_as_new!(scalar::nested::make_array::MakeArray);
    same_as_new!(scalar::nested::reverse::ArrayReverse);
    same_as_new!(scalar::string::bit_length::BitLengthFunc);
    same_as_new!(scalar::string::octet_length::OctetLengthFunc);
    same_as_new!(scalar::string::to_hex::ToHexFunc);
    same_as_new!(scalar::core::arrowtypeof::ArrowTypeOfFunc);
    same_as_new!(scalar::core::nullif::NullIfFunc);
    same_as_new!(scalar::crypto::digest::DigestFunc);
    same_as_new!(scalar::math::cot::CotFunc);
    same_as_new!(scalar::math::factorial::FactorialFunc);
    same_as_new!(scalar::math::nans::IsNanFunc);
    same_as_new!(scalar::math::nanvl::NanvlFunc);
    same_as_new!(scalar::math::pi::PiFunc);
    same_as_new!(scalar::math::random::RandomFunc);
    same_as_new!(scalar::nested::array_add::ArrayAdd);
    same_as_new!(scalar::nested::array_avg::ArrayAvg);
    same_as_new!(scalar::nested::array_compact::ArrayCompact);
    same_as_new!(scalar::nested::array_normalize::ArrayNormalize);
    same_as_new!(scalar::nested::array_product::ArrayProduct);
    same_as_new!(scalar::nested::array_scale::ArrayScale);
    same_as_new!(scalar::nested::array_subtract::ArraySubtract);
    same_as_new!(scalar::nested::array_sum::ArraySum);
    same_as_new!(scalar::nested::dimension::ArrayDims);
    same_as_new!(scalar::nested::except::ArrayExcept);
    same_as_new!(scalar::nested::flatten::Flatten);
    same_as_new!(scalar::nested::map_entries::MapEntriesFunc);
    same_as_new!(scalar::nested::map_extract::MapExtract);
    same_as_new!(scalar::nested::map_keys::MapKeysFunc);
    same_as_new!(scalar::string::btrim::BTrimFunc);
    same_as_new!(scalar::string::lower::LowerFunc);
    same_as_new!(scalar::string::ltrim::LtrimFunc);
    same_as_new!(scalar::string::rtrim::RtrimFunc);
    same_as_new!(scalar::string::upper::UpperFunc);
    same_as_new!(scalar::string::uuid::UuidFunc);
    same_as_new!(scalar::unicode::left::LeftFunc);
    same_as_new!(scalar::unicode::lpad::LPadFunc);
    same_as_new!(scalar::unicode::reverse::ReverseFunc);
    same_as_new!(scalar::unicode::right::RightFunc);
    same_as_new!(scalar::unicode::rpad::RPadFunc);
}

/// Asserts that the default, the old constructor and the one with the default options make the same function.
macro_rules! same_as_default_options {
    ($kind:ty) => {{
        let options = ConfigOptions::default();
        let made = <$kind>::default();
        assert_eq!(made, <$kind>::new_with_config(&options), "{}", stringify!($kind));
        #[expect(deprecated, reason = "the constructor of the original stays callable")]
        let old = <$kind>::new();
        assert_eq!(made, old, "{}", stringify!($kind));
    }};
}

#[test]
fn the_timestamp_functions_take_the_zone_of_the_default_options() {
    same_as_default_options!(ToTimestampFunc);
    same_as_default_options!(ToTimestampSecondsFunc);
    same_as_default_options!(ToTimestampMillisFunc);
    same_as_default_options!(ToTimestampMicrosFunc);
    same_as_default_options!(ToTimestampNanosFunc);
    let now = NowFunc::default();
    assert_eq!(now, NowFunc::new_with_config(&ConfigOptions::default()));
    assert_eq!(now.name(), "now");
    assert_eq!(now.aliases(), ["current_timestamp".to_string()]);
}

#[test]
fn functions_typed_by_their_fields_refuse_to_be_typed_by_types_alone() {
    use scalar::nested::{concat, map_values, remove, replace};
    for function in [
        concat::array_append_udf(),
        concat::array_prepend_udf(),
        replace::array_replace_udf(),
        replace::array_replace_n_udf(),
        replace::array_replace_all_udf(),
        remove::array_remove_udf(),
        remove::array_remove_n_udf(),
        remove::array_remove_all_udf(),
        map_values::map_values_udf(),
    ] {
        let error = function.return_type(&[]).expect_err(function.name());
        assert!(
            error.to_string().contains("return_field_from_args should be used instead"),
            "{}: {error}",
            function.name()
        );
    }
    // NVL2 gives the type of its second argument.
    let nvl2 = scalar::core::nvl2();
    let types = [
        teseladb_columns::datatypes::DataType::Boolean,
        teseladb_columns::datatypes::DataType::Int64,
        teseladb_columns::datatypes::DataType::Int64,
    ];
    assert_eq!(nvl2.return_type(&types).ok(), Some(teseladb_columns::datatypes::DataType::Int64));
}

#[test]
fn a_default_digest_is_empty_and_keeps_one_hundred_centroids() {
    let digest = TDigest::default();
    assert_eq!(digest.max_size(), DEFAULT_MAX_SIZE);
    assert_eq!(digest.count(), 0.0);
    assert_eq!(digest.sum(), 0.0);
    assert!(digest.min().is_nan() && digest.max().is_nan());
    assert!(digest.centroids().is_empty());

    let centroid = Centroid::default();
    assert_eq!((centroid.mean(), centroid.weight()), (0.0, 1.0));
}

#[test]
fn a_digest_made_from_one_centroid_holds_its_weight_and_mean() {
    let digest = TDigest::new_with_centroid(10, Centroid::new(5.0, 2.0));
    assert_eq!(digest.max_size(), 10);
    assert_eq!(digest.count(), 2.0);
    assert_eq!(digest.sum(), 10.0);
    assert_eq!((digest.min(), digest.max()), (5.0, 5.0));
    assert_eq!(digest.centroids(), [Centroid::new(5.0, 2.0)]);
}

#[test]
fn a_noop_accumulator_gives_its_fixed_value_whatever_it_is_given() -> Result<()> {
    let values: ArrayRef = Rc::new(Int64Array::from(vec![1, 2, 3]));
    let mut null = NoopAccumulator::default();
    null.update_batch(&[Rc::clone(&values)])?;
    null.merge_batch(&[Rc::clone(&values)])?;
    assert_eq!(null.evaluate()?, ScalarValue::Null);
    assert_eq!(null.state()?, vec![ScalarValue::Null]);
    assert!(null.size() >= std::mem::size_of::<ScalarValue>());

    let mut zero = NoopAccumulator::new(ScalarValue::Int64(Some(0)));
    zero.update_batch(&[values])?;
    assert_eq!(zero.evaluate()?, ScalarValue::Int64(Some(0)));
    Ok(())
}
