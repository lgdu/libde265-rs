# SPDX-License-Identifier: LGPL-3.0-or-later
cmake_minimum_required(VERSION 3.15)
project(de265_client LANGUAGES C)

# Only search the staged SDK, including expected failures. A system install
# must never rescue an incorrect package.
set(search CONFIG PATHS "${CMAKE_PREFIX_PATH}" NO_DEFAULT_PATH)
foreach(version IN ITEMS 1.1 1.1.2 1.1.4 2.0.0)
  find_package(libde265 ${version} QUIET ${search})
  if(libde265_FOUND OR NOT libde265_CONSIDERED_VERSIONS STREQUAL "1.1.3")
    message(FATAL_ERROR "Expected libde265 1.1.3 to reject ${version}")
  endif()
endforeach()
find_package(libde265 1.1.3.1 EXACT QUIET ${search})
if(libde265_FOUND)
  message(FATAL_ERROR "An exact tweak mismatch was accepted")
endif()

# Test the metadata word-size guard without requiring a second compiler.
function(check_wrong_pointer_size)
  set(CMAKE_SIZEOF_VOID_P 4)
  find_package(libde265 1.1.3 EXACT QUIET ${search})
  if(libde265_FOUND)
    message(FATAL_ERROR "A 64-bit SDK was selected for a 32-bit client")
  endif()
endfunction()
check_wrong_pointer_size()

find_package(libde265 REQUIRED ${search})
find_package(libde265 1.1.3.1 REQUIRED ${search})
find_package(libde265 1.1.3 EXACT REQUIRED ${search})
get_target_property(kind de265 TYPE)
get_target_property(imported de265 IMPORTED)
get_target_property(headers de265 INTERFACE_INCLUDE_DIRECTORIES)
get_target_property(soname de265 IMPORTED_SONAME_RELEASE)
get_target_property(location de265 IMPORTED_LOCATION_RELEASE)
get_filename_component(location "${location}" REALPATH)
get_filename_component(expected "${CMAKE_PREFIX_PATH}/lib/libde265.so.0" REALPATH)
if(NOT imported OR NOT kind STREQUAL "SHARED_LIBRARY"
   OR NOT libde265_VERSION STREQUAL "1.1.3" OR NOT soname STREQUAL "libde265.so.0"
   OR NOT headers STREQUAL "${CMAKE_PREFIX_PATH}/include" OR NOT location STREQUAL expected)
  message(FATAL_ERROR "Unexpected libde265 package or target")
endif()

add_executable(decode decode.c)
target_link_libraries(decode PRIVATE de265)
