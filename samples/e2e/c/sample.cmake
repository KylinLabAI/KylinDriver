# Shared CMake plumbing for the C desktop samples.
#
# Each sample's CMakeLists.txt defines SAMPLE_NAME / SAMPLE_LANGUAGE and
# includes this file. The shared runner (`kylindriver_e2e.c`) is compiled in
# and the packaged slice is copied next to the executable so the runtime
# loader in `api_load` finds `lib/<name>` or `<exe dir>/<name>` without any
# environment variable (XE-20 hides it to prove the hard-failure path).

if(NOT DEFINED SAMPLE_NAME)
    message(FATAL_ERROR "SAMPLE_NAME must be set before including sample.cmake")
endif()
if(NOT DEFINED KYLINDRIVER_PLATFORM)
    message(FATAL_ERROR "KYLINDRIVER_PLATFORM must be set before including sample.cmake")
endif()

set(KYLINDRIVER_ROOT "${CMAKE_CURRENT_LIST_DIR}/../../..")
set(KYLINDRIVER_INCLUDE_DIR "${KYLINDRIVER_ROOT}/build/include"
    CACHE PATH "Directory holding the generated kylindriver.h")
set(KYLINDRIVER_RELEASE_DIR "${KYLINDRIVER_ROOT}/build/${KYLINDRIVER_PLATFORM}/release"
    CACHE PATH "Release tree produced by scripts/build.py")

if(WIN32)
    set(KD_SLICE "${KYLINDRIVER_RELEASE_DIR}/lib/kylindriver.dll")
elseif(APPLE)
    set(KD_SLICE "${KYLINDRIVER_RELEASE_DIR}/lib/libkylindriver.dylib")
else()
    set(KD_SLICE "${KYLINDRIVER_RELEASE_DIR}/lib/libkylindriver.so")
endif()

if(NOT EXISTS "${KYLINDRIVER_INCLUDE_DIR}/kylindriver.h")
    message(FATAL_ERROR
        "kylindriver.h not found under ${KYLINDRIVER_INCLUDE_DIR}. "
        "Run `python scripts/build.py build --platform ${KYLINDRIVER_PLATFORM}` first.")
endif()

add_executable(${SAMPLE_NAME}
    main.c
    "${CMAKE_CURRENT_LIST_DIR}/kylindriver_e2e.c")
target_include_directories(${SAMPLE_NAME} PRIVATE "${KYLINDRIVER_INCLUDE_DIR}")
set_target_properties(${SAMPLE_NAME} PROPERTIES
    C_STANDARD 11
    C_STANDARD_REQUIRED ON
    RUNTIME_OUTPUT_DIRECTORY "${CMAKE_BINARY_DIR}/bin")

if(EXISTS "${KD_SLICE}")
    add_custom_command(TARGET ${SAMPLE_NAME} POST_BUILD
        COMMAND ${CMAKE_COMMAND} -E copy_if_different
                "${KD_SLICE}" "$<TARGET_FILE_DIR:${SAMPLE_NAME}>/")
else()
    message(WARNING
        "No packaged slice at ${KD_SLICE}; the sample will fail closed until it is staged.")
endif()
