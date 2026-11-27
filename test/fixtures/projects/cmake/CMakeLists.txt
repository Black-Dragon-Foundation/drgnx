cmake_minimum_required(VERSION 3.20)
project(fixture C)
enable_testing()
add_executable(one src/one.c)
add_test(NAME one COMMAND one)
# Red when the run sets FIXTURE_RED=1.
add_test(NAME red_on_request COMMAND sh -c "test -z \"$FIXTURE_RED\"")
