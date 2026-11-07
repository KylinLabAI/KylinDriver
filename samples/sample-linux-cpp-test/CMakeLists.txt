cmake_minimum_required(VERSION 3.16)
project(sample_linux_cpp_test C)

set(SAMPLE_NAME sampleLinuxCppTest)
set(SAMPLE_LANGUAGE cpp)
set(KYLINDRIVER_PLATFORM "linux-x64" CACHE STRING "Packaged slice to load")
include("${CMAKE_CURRENT_LIST_DIR}/../e2e/c/sample.cmake")
