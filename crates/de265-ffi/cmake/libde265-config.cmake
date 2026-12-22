# SPDX-License-Identifier: LGPL-3.0-or-later
# Match the unnamespaced shared target installed by libde265 1.1.3.
if(TARGET de265)
  return()
endif()

get_filename_component(_libde265_prefix "${CMAKE_CURRENT_LIST_DIR}/../../.." ABSOLUTE)
if(NOT EXISTS "${_libde265_prefix}/lib/libde265.so.0")
  message(FATAL_ERROR "Missing libde265 shared library in ${_libde265_prefix}/lib")
endif()
add_library(de265 SHARED IMPORTED)
set_target_properties(de265 PROPERTIES
  IMPORTED_CONFIGURATIONS RELEASE
  IMPORTED_LOCATION_RELEASE "${_libde265_prefix}/lib/libde265.so.0"
  IMPORTED_SONAME_RELEASE "libde265.so.0"
  INTERFACE_INCLUDE_DIRECTORIES "${_libde265_prefix}/include"
)
unset(_libde265_prefix)
