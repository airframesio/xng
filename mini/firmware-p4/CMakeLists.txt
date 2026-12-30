cmake_minimum_required(VERSION 3.16)

file(STRINGS ../Cargo.toml _version REGEX "^version = ")
string(REGEX REPLACE ".*\"(.*)\".*" "\\1" PROJECT_VER "${_version}")

include($ENV{IDF_PATH}/tools/cmake/project.cmake)
# Only what main asks for.
idf_build_set_property(MINIMAL_BUILD ON)
project(xng-mini)
