# SPDX-FileCopyrightText: (C) 2025 Deskflow Developers
# SPDX-License-Identifier: MIT

if(WIN32)
  set(extra_libs version app mt net)
endif()

create_test(
  NAME ServerConfigTests
  DEPENDS server
  LIBS base arch ${extra_libs}
  SOURCE ServerConfigTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/server"
)

create_test(
  NAME ServerTests
  DEPENDS server
  LIBS base arch ${extra_libs}
  SOURCE ServerTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/server"
)

create_test(
  NAME ClientProxyTests
  DEPENDS server
  LIBS base arch io mt net platform app ${extra_libs}
  SOURCE ClientProxyTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/server"
)

# 此测试在独立 Xvfb 内启动真实 core，并使用调试符号区分 close() 和对象析构。
option(TEST_SOCKET_LIFETIME "Run the Linux Xvfb/GDB socket lifetime regression" OFF)
if(CMAKE_SYSTEM_NAME STREQUAL "Linux" AND BUILD_X11_SUPPORT AND TEST_SOCKET_LIFETIME)
  find_package(Python3 REQUIRED COMPONENTS Interpreter)
  find_program(SOCKET_TEST_XVFB xvfb-run REQUIRED)
  find_program(SOCKET_TEST_GDB gdb REQUIRED)
  add_test(NAME ClientSocketLifetime
    COMMAND ${Python3_EXECUTABLE} "${CMAKE_CURRENT_SOURCE_DIR}/socket_lifetime.py" $<TARGET_FILE:deskflow-core>)
  set_tests_properties(ClientSocketLifetime PROPERTIES TIMEOUT 75)
  set_property(GLOBAL APPEND PROPERTY ${CMAKE_PROJECT_NAME}_tests deskflow-core)
endif()
