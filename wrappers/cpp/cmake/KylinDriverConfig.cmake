# KylinDriver CMake package for the packaged C ABI.
#
#   find_package(KylinDriver REQUIRED CONFIG
#                PATHS <repo>/wrappers/cpp)
#   target_link_libraries(app PRIVATE KylinDriver::kylindriver)
#
# There is no handwritten header: the include directory is the generated
# `kylindriver.h` from `scripts/build.py`, which is the single source of
# truth for the ABI.
#
# This package is repo-local: `KYLINDRIVER_ROOT` points at the checkout that
# contains `build/include/kylindriver.h` and `build/<platform>/release/lib`.
# It is intentionally not installed, because the generated header and the
# packaged slice live under the consumer's build tree.

if(NOT KYLINDRIVER_ROOT)
    get_filename_component(KYLINDRIVER_ROOT "${CMAKE_CURRENT_LIST_DIR}/../../.." ABSOLUTE)
endif()
set(KYLINDRIVER_PLATFORM "" CACHE STRING "Packaged slice, e.g. windows-x64")
if(NOT KYLINDRIVER_PLATFORM)
    if(WIN32)
        set(KYLINDRIVER_PLATFORM "windows-x64")
    elseif(APPLE)
        set(KYLINDRIVER_PLATFORM "darwin-arm64")
    else()
        set(KYLINDRIVER_PLATFORM "linux-x64")
    endif()
endif()

set(_kd_include "${KYLINDRIVER_ROOT}/build/include")
set(_kd_release "${KYLINDRIVER_ROOT}/build/${KYLINDRIVER_PLATFORM}/release")

if(NOT EXISTS "${_kd_include}/kylindriver.h")
    message(FATAL_ERROR
        "KylinDriver is not built for ${KYLINDRIVER_PLATFORM}: missing ${_kd_include}/kylindriver.h")
endif()

set(KYLINDRIVER_INCLUDE_DIR "${_kd_include}" CACHE PATH
    "Generated kylindriver.h directory" FORCE)
set(KYLINDRIVER_RELEASE_DIR "${_kd_release}" CACHE PATH
    "Packaged ${KYLINDRIVER_PLATFORM} release directory" FORCE)

if(NOT TARGET KylinDriver::kylindriver)
    add_library(KylinDriver::kylindriver SHARED IMPORTED)
    set_target_properties(KylinDriver::kylindriver PROPERTIES
        INTERFACE_INCLUDE_DIRECTORIES "${_kd_include}")
    if(WIN32)
        set_target_properties(KylinDriver::kylindriver PROPERTIES
            IMPORTED_IMPLIB "${_kd_release}/lib/kylindriver.lib"
            IMPORTED_LOCATION "${_kd_release}/lib/kylindriver.dll")
    elseif(APPLE)
        set_target_properties(KylinDriver::kylindriver PROPERTIES
            IMPORTED_LOCATION "${_kd_release}/lib/libkylindriver.dylib")
    else()
        set_target_properties(KylinDriver::kylindriver PROPERTIES
            IMPORTED_LOCATION "${_kd_release}/lib/libkylindriver.so")
    endif()
endif()

set(KylinDriver_FOUND TRUE)
