# SPDX-License-Identifier: MIT
set(DESKSEND_BUILD_REVISION "" CACHE STRING "Git revision used to build DeskSend (optional for source archives)")
set(_revision "${DESKSEND_BUILD_REVISION}")
if(NOT _revision AND (EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/.git" OR EXISTS "${CMAKE_CURRENT_SOURCE_DIR}/../.git"))
  find_package(Git QUIET)
  if(Git_FOUND)
    execute_process(COMMAND "${GIT_EXECUTABLE}" rev-parse --verify HEAD
      WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
      RESULT_VARIABLE _status OUTPUT_VARIABLE _revision ERROR_QUIET OUTPUT_STRIP_TRAILING_WHITESPACE)
    if(NOT _status EQUAL 0)
      set(_revision "")
    else()
      # 分支前进或切换时，让增量构建重新生成版本头文件。
      execute_process(COMMAND "${GIT_EXECUTABLE}" symbolic-ref -q HEAD
        WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
        OUTPUT_VARIABLE _ref OUTPUT_STRIP_TRAILING_WHITESPACE ERROR_QUIET)
      foreach(_path IN ITEMS HEAD packed-refs "${_ref}")
        if(_path)
          execute_process(COMMAND "${GIT_EXECUTABLE}" rev-parse --git-path "${_path}"
            WORKING_DIRECTORY "${CMAKE_CURRENT_SOURCE_DIR}"
            OUTPUT_VARIABLE _path_value OUTPUT_STRIP_TRAILING_WHITESPACE)
          get_filename_component(_absolute "${_path_value}" ABSOLUTE BASE_DIR "${CMAKE_CURRENT_SOURCE_DIR}")
          if(EXISTS "${_absolute}")
            set_property(DIRECTORY APPEND PROPERTY CMAKE_CONFIGURE_DEPENDS "${_absolute}")
          endif()
        endif()
      endforeach()
    endif()
  endif()
endif()
set(GIT_SHA_SHORT "")
if(_revision)
  string(LENGTH "${_revision}" _length)
  if(_length LESS 8 OR _length GREATER 64 OR NOT _revision MATCHES "^[0-9A-Fa-f]+$")
    message(FATAL_ERROR "DESKSEND_BUILD_REVISION must be a Git hash with at least 8 hexadecimal digits")
  endif()
  string(SUBSTRING "${_revision}" 0 8 GIT_SHA_SHORT)
  string(TOLOWER "${GIT_SHA_SHORT}" GIT_SHA_SHORT)
endif()
