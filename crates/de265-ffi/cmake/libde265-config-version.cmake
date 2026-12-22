# SPDX-License-Identifier: LGPL-3.0-or-later
# Same policy as upstream's write_basic_package_version_file(ExactVersion).
set(PACKAGE_VERSION "1.1.3")
if(PACKAGE_FIND_VERSION_RANGE)
  message(AUTHOR_WARNING "libde265 uses ExactVersion. Only the lower endpoint will be used.")
endif()
# Compatibility ignores an optional tweak. EXACT compares the full spelling.
set(PACKAGE_VERSION_COMPATIBLE FALSE)
if(PACKAGE_FIND_VERSION_COUNT GREATER 2 AND PACKAGE_FIND_VERSION_MAJOR EQUAL 1
   AND PACKAGE_FIND_VERSION_MINOR EQUAL 1 AND PACKAGE_FIND_VERSION_PATCH EQUAL 3)
  set(PACKAGE_VERSION_COMPATIBLE TRUE)
endif()
if(PACKAGE_FIND_VERSION STREQUAL PACKAGE_VERSION)
  set(PACKAGE_VERSION_EXACT TRUE)
endif()

# The SDK targets 64-bit x86-64 and AArch64 Linux.
if(NOT "${CMAKE_SIZEOF_VOID_P}" STREQUAL "" AND NOT CMAKE_SIZEOF_VOID_P STREQUAL "8")
  set(PACKAGE_VERSION "${PACKAGE_VERSION} (64bit)")
  set(PACKAGE_VERSION_UNSUITABLE TRUE)
endif()
