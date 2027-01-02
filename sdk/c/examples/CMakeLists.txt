cmake_minimum_required(VERSION 3.21)

set(GEOTRACE_C_EXAMPLES
    write_basic
    navigation_only
    navigation_polling
    read_file
    with_satellites
    event_markers
    channels
    from_csv
    from_multiple_sources
    log_sink
    gold_dataset
)

foreach(example ${GEOTRACE_C_EXAMPLES})
    add_executable(${example} ${example}.c)
    target_link_libraries(${example} PRIVATE GeoTrace::C geotrace_sanitizers)

    if(MSVC)
        target_compile_options(${example} PRIVATE /W4 /WX
            /D_CRT_SECURE_NO_WARNINGS
            /wd4702  # unreachable code: dummy returns after exit() in FAILF macro
        )
    else()
        target_compile_options(${example} PRIVATE
            -Wall -Wextra -Wpedantic
            -Wshadow -Wstrict-prototypes -Wcast-qual -Wformat=2
            -Wmissing-declarations -Wconversion
            -Werror
        )
    endif()
endforeach()

# Register self-contained examples as `ctest` smoke tests so CI runs them.
# `gold_dataset` needs the CSV fixtures and writes into the source tree, so it is
# exercised separately by the `test-gold-c` recipe and excluded here.
foreach(example navigation_only navigation_polling write_basic read_file with_satellites event_markers channels from_csv
                from_multiple_sources log_sink)
    add_test(NAME example_${example} COMMAND ${example})
    set_tests_properties(example_${example} PROPERTIES
        ENVIRONMENT "${GEOTRACE_SANITIZE_TEST_ENVIRONMENT}"
    )
endforeach()

# `read_file` also takes a .gtd path. Run it a second time over the minimal
# fixture the unit tests use, which covers the path a caller supplies.
set(GTD_MINIMAL_FIXTURE "${CMAKE_CURRENT_SOURCE_DIR}/../tests/fixtures/minimal.gtd")
if(EXISTS "${GTD_MINIMAL_FIXTURE}")
    add_test(NAME example_read_file_fixture COMMAND read_file "${GTD_MINIMAL_FIXTURE}")
    set_tests_properties(example_read_file_fixture PROPERTIES
        ENVIRONMENT "${GEOTRACE_SANITIZE_TEST_ENVIRONMENT}"
    )
endif()
