cmake_minimum_required(VERSION 3.21)

set(GEOTRACE_CPP_EXAMPLES
    write_basic
    navigation_only
    read_file
    with_satellites
    event_markers
    channels
    typed_events
    from_csv
    from_multiple_sources
    log_sink
    gold_dataset
    navigation_polling
)

foreach(example ${GEOTRACE_CPP_EXAMPLES})
    add_executable(${example} ${example}.cpp)
    target_link_libraries(${example} PRIVATE GeoTrace::Cpp geotrace_sanitizers)

    if(MSVC)
        target_compile_options(${example} PRIVATE /W4 /WX /wd4100)
    else()
        target_compile_options(${example} PRIVATE
            -Wall -Wextra -Wpedantic
            -Wshadow -Wnon-virtual-dtor -Woverloaded-virtual
            -Wcast-qual -Wformat=2 -Wmissing-declarations
            -Wconversion -Wold-style-cast
            -Werror
        )
    endif()

    # On Unix, GeoTrace::C is a shared library. Embed an RPATH so the example
    # binaries find it when run via `ctest` without LD_LIBRARY_PATH.
    if(NOT WIN32)
        set_target_properties(${example} PROPERTIES
            BUILD_RPATH "$<TARGET_FILE_DIR:GeoTrace::C>"
        )
    endif()
endforeach()

# Register self-contained examples as `ctest` smoke tests so CI runs them.
# `gold_dataset` needs the CSV fixtures and writes into the source tree, so it is
# exercised separately by the `test-gold-cpp` recipe and excluded here.
foreach(example navigation_only write_basic read_file with_satellites event_markers channels typed_events from_csv
                from_multiple_sources log_sink navigation_polling)
    add_test(NAME example_${example} COMMAND ${example})
    set_tests_properties(example_${example} PROPERTIES
        ENVIRONMENT "${GEOTRACE_SANITIZE_TEST_ENVIRONMENT}"
    )
endforeach()

foreach(example navigation_polling navigation_only)
    set(no_exceptions_target "${example}_no_exceptions")
    add_executable(${no_exceptions_target} ${example}.cpp)
    target_link_libraries(${no_exceptions_target} PRIVATE GeoTrace::Cpp geotrace_sanitizers)
    if(MSVC)
        target_compile_options(${no_exceptions_target} PRIVATE /EHs-c-)
    else()
        target_compile_options(${no_exceptions_target} PRIVATE -fno-exceptions)
    endif()
    add_test(NAME example_${no_exceptions_target} COMMAND ${no_exceptions_target})
    foreach(target ${example} ${no_exceptions_target})
        set(working_directory "${CMAKE_CURRENT_BINARY_DIR}/${target}-output")
        file(MAKE_DIRECTORY "${working_directory}")
        set_tests_properties(example_${target} PROPERTIES
            WORKING_DIRECTORY "${working_directory}"
            ENVIRONMENT "${GEOTRACE_SANITIZE_TEST_ENVIRONMENT}"
        )
    endforeach()
endforeach()
