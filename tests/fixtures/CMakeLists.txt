cmake_minimum_required(VERSION 3.16)
project(smelter_probe LANGUAGES C)
add_executable(probe probe.c)
add_custom_target(verify ALL COMMAND probe DEPENDS probe VERBATIM)
