#include <doctest/doctest.h>
#include <geotrace/geotrace.hpp>

#ifdef GEOTRACE_CPP_NO_EXCEPTIONS
#include <geotrace.h>
#endif

#include <array>
#include <optional>
#include <string>

#include "test_timestamps.hpp"

using geotrace::Channel;
using geotrace::FileBuilder;
using geotrace::NavFile;

TEST_CASE("channels: description presence survives repeated roundtrips") {
    const std::array<std::optional<std::string>, 3> descriptions{std::nullopt, std::string{},
                                                                 std::string{"sensor temperature"}};
    for (const auto &description : descriptions) {
        CAPTURE(description.has_value());
        Channel channel{};
        channel.name = "temperature";
        channel.description = description;
        channel.times = {fix_timestamp()};
        channel.values = {20.0};

        FileBuilder builder;
        builder.add_channel(channel);
        auto built = builder.try_finish();
        REQUIRE(built.is_ok());
        auto bytes = built.value().try_to_bytes();
        REQUIRE(bytes.is_ok());
        auto loaded = NavFile::try_from_bytes(bytes.value());
        REQUIRE(loaded.is_ok());
        auto read = loaded.value().try_channel(0);
        REQUIRE(read.is_ok());
        CHECK(read.value().description == description);

        channel.description = read.value().description;
        FileBuilder second_builder;
        second_builder.add_channel(channel);
        auto rebuilt = second_builder.try_finish();
        REQUIRE(rebuilt.is_ok());
        auto rewritten = rebuilt.value().try_to_bytes();
        REQUIRE(rewritten.is_ok());
        auto reloaded = NavFile::try_from_bytes(rewritten.value());
        REQUIRE(reloaded.is_ok());
        auto reread = reloaded.value().try_channel(0);
        REQUIRE(reread.is_ok());
        CHECK(reread.value().description == description);
    }
}

TEST_CASE("channels: a description with a nul byte reports InvalidChannelError") {
    Channel channel{};
    channel.name = "temperature";
    channel.description = std::string{"before"} + '\0' + "after";
    channel.times = {fix_timestamp()};
    channel.values = {20.0};

    FileBuilder builder;
#ifdef GEOTRACE_CPP_NO_EXCEPTIONS
    builder.add_channel(channel);
    CHECK(builder.status().code == GTD_ERR_INVALID_CHANNEL);
    CHECK(builder.status().description ==
          "channel \"temperature\": the description has a nul byte at offset 6");
    CHECK(builder.try_finish().is_err());
#else
    CHECK_THROWS_WITH_AS(builder.add_channel(channel),
                         "channel \"temperature\": the description has a nul byte at offset 6",
                         geotrace::InvalidChannelError);
#endif
}
