# Convenience entry point for a hand build from `wrappers/arkts/`.
#
# `scripts/build.py` configures `native/` directly (and passes the OHOS
# toolchain plus KYLINDRIVER_BUNDLE_DIR), so this file is not on the shipping path.
# It exists so that `cmake -S wrappers/arkts -B <build>` does the same thing a
# developer would expect.

cmake_minimum_required(VERSION 3.5)

project(kylindriver_arkts LANGUAGES C CXX)

add_subdirectory(native)
