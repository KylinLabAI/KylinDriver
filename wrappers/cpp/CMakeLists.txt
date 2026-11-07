# The C++ wrapper is a link contract, not code: the ABI is the generated
# `kylindriver.h` plus the packaged shared library. This project verifies that
# the generated header exists and points consumers at the package config in
# `cmake/KylinDriverConfig.cmake`. Nothing is installed: the header and slice
# stay under the consumer's `build/` tree.

cmake_minimum_required(VERSION 3.16)
project(KylinDriverCppWrapper NONE)

get_filename_component(_kd_root "${CMAKE_CURRENT_LIST_DIR}/../.." ABSOLUTE)
if(NOT EXISTS "${_kd_root}/build/include/kylindriver.h")
    message(FATAL_ERROR
        "generated header missing: run `python scripts/build.py build` first "
        "(${_kd_root}/build/include/kylindriver.h)")
endif()
message(STATUS "KylinDriver C++ package root: ${_kd_root}")
