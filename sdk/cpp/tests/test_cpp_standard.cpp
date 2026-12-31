#include <geotrace/geotrace.hpp>

#include <compare>
#include <concepts>
#include <span>
#include <utility>

static_assert(std::same_as<geotrace::span<const int>, std::span<const int>>);
static_assert(std::same_as<decltype(std::declval<geotrace::Timestamp>() <=>
                                    std::declval<geotrace::Timestamp>()),
                           std::strong_ordering>);
static_assert(std::same_as<decltype(geotrace::Angle::degrees(0) <=> geotrace::Angle::degrees(1)),
                           std::partial_ordering>);
static_assert(std::same_as<decltype(geotrace::Velocity::mps(0) <=> geotrace::Velocity::mps(1)),
                           std::partial_ordering>);
static_assert(geotrace::Angle::degrees(0) < geotrace::Angle::degrees(1));
static_assert(geotrace::Velocity::mps(0) != geotrace::Velocity::mps(1));
