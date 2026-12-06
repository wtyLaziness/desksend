# SPDX-FileCopyrightText: (C) 2025 Deskflow Developers
# SPDX-License-Identifier: MIT

add_subdirectory(config)
add_subdirectory(core)

create_test(
  NAME VersionCheckerTests
  DEPENDS gui
  SOURCE VersionCheckerTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/gui"
)

create_test(
  NAME LoggerTests
  DEPENDS gui
  SOURCE LoggerTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/gui"
)

create_test(
  NAME StyleUtilsTests
  DEPENDS gui
  SOURCE StyleUtilsTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/gui"
)

create_test(
  NAME SettingsDialogTests
  DEPENDS gui
  SOURCE SettingsDialogTests.cpp
  WORKING_DIRECTORY "${CMAKE_BINARY_DIR}/src/lib/gui"
)

# 为语言预览回归单独生成翻译，避免与其他测试共享文件。
find_package(Qt6 REQUIRED COMPONENTS LinguistTools)
add_custom_command(TARGET SettingsDialogTests POST_BUILD
  COMMAND ${CMAKE_COMMAND} -E make_directory "$<TARGET_FILE_DIR:SettingsDialogTests>/translations"
  COMMAND Qt6::lrelease -silent "${CMAKE_SOURCE_DIR}/translations/deskflow_en.ts"
          -qm "$<TARGET_FILE_DIR:SettingsDialogTests>/translations/deskflow_en.qm"
  COMMAND Qt6::lrelease -silent "${CMAKE_SOURCE_DIR}/translations/deskflow_zh_CN.ts"
          -qm "$<TARGET_FILE_DIR:SettingsDialogTests>/translations/deskflow_zh_CN.qm"
  VERBATIM
)
