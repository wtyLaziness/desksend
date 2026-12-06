/*
 * Deskflow -- mouse and keyboard sharing utility
 * SPDX-FileCopyrightText: (C) 2025 - 2026 Chris Rizzitello <sithlord48@gmail.com>
 * SPDX-FileCopyrightText: (C) 2024 - 2025 Synergy App Ltd
 * SPDX-License-Identifier: GPL-2.0-only WITH LicenseRef-OpenSSL-Exception
 */

#include "CoreProcess.h"

#include "common/ExitCodes.h"
#include "gui/ipc/CoreIpcClient.h"
#include "gui/ipc/DaemonIpcClient.h"

#if defined(Q_OS_MACOS)
#include "OSXHelpers.h"
#endif

#ifdef Q_OS_LINUX
#include <signal.h>
#include <sys/prctl.h>
#endif

#ifdef Q_OS_WIN
#include "arch/win32/ArchDaemonWindows.h"
#include "arch/win32/ArchMiscWindows.h"

#ifndef WIN32_LEAN_AND_MEAN
#define WIN32_LEAN_AND_MEAN
#endif
#include <windows.h>
#endif

#include <QByteArray>
#include <QCoreApplication>
#include <QDir>
#include <QFile>
#include <QJsonArray>
#include <QJsonDocument>
#include <QMetaEnum>
#include <QMutexLocker>
#include <QPointer>
#include <QRegularExpression>

namespace deskflow::gui {

const int kRetryDelay = 1000;
const auto kLineSplitRegex = QRegularExpression("\r|\n|\r\n");

QString CoreProcess::processModeToString(const Settings::ProcessMode mode)
{
  return QVariant::fromValue(mode).toString().toLower();
}

QString CoreProcess::processStateToString(const CoreProcess::ProcessState state)
{
  return QVariant::fromValue(state).toString().toLower();
}

/**
 * @brief Wraps options that contain spaces in quotes
 *
 * Useful to handle things like paths with spaces (e.g. "C:\Program Files").
 *
 * Can also be used to create a representation of a command that can be pasted
 * into a terminal.
 */
QString CoreProcess::makeQuotedArgs(const QString &app, const QStringList &args)
{
  QStringList command = {app};
  command.append(args);

  static const auto quote = QStringLiteral("\"");
  static const auto space = QStringLiteral(" ");
  QStringList quoted;
  for (const auto &item : std::as_const(command)) {
    auto temp = item.simplified();
    if (const auto wrapped = (temp.startsWith(quote) && temp.endsWith(quote)); temp.contains(space) && !wrapped) {
      temp = QStringLiteral("%1%2%1").arg(quote, temp);
    }
    quoted.append(temp);
  }

  return quoted.join(space);
}

/**
 * @brief If IPv6, ensures the IP is surround in square brackets.
 */
QString CoreProcess::wrapIpv6(const QString &address)
{
  static const auto colon = QStringLiteral(":");
  static const auto openBracket = QStringLiteral("[");
  static const auto closeBracket = QStringLiteral("]");

  if (!address.contains(colon) || address.isEmpty()) {
    return address;
  }

  QString wrapped = address;

  if (!address.startsWith(openBracket)) {
    wrapped.prepend(openBracket);
  }

  if (!address.endsWith(closeBracket)) {
    wrapped.append(closeBracket);
  }

  return wrapped;
}

//
// CoreProcess
//

CoreProcess::CoreProcess(const ServerConfig &serverConfig)
    : m_serverConfig(serverConfig),
      m_daemonIpcClient{new ipc::DaemonIpcClient(this)}
{
  m_appPath = QStringLiteral("%1/%2").arg(QCoreApplication::applicationDirPath(), kCoreBinName);
  if (!QFile::exists(m_appPath)) {
    qCritical("core server binary does not exist");
  }

  connect(m_daemonIpcClient, &ipc::DaemonIpcClient::connected, this, &CoreProcess::daemonIpcClientConnected);
  connect(m_daemonIpcClient, &ipc::DaemonIpcClient::connectionFailed, this, [this] {
    if (m_lastProcessMode != ProcessMode::Service)
      return;
    if (m_processState == ProcessState::Starting) {
      stop(ProcessMode::Service);
      Q_EMIT error(Error::StartFailed);
    } else if (m_processState == ProcessState::Stopping) {
      // 未发送停止命令时保留原运行状态，允许用户重试，也不启动第二个核心。
      disconnect(m_pendingDaemonCommand);
      m_restartAfterStop = false;
      setProcessState(ProcessState::Started);
    }
  });
  connect(
      m_daemonIpcClient, &ipc::DaemonIpcClient::connectionFailed, this, &CoreProcess::daemonIpcClientConnectionFailed
  );
  connect(m_daemonIpcClient, &ipc::DaemonIpcClient::logPathReceived, this, &CoreProcess::setupDaemonLogTail);

  connect(&m_retryTimer, &QTimer::timeout, this, [this] {
    if (m_processState == ProcessState::RetryPending) {
      start();
    } else {
      qDebug("retry cancelled, process state is not retry pending");
    }
  });
}

CoreProcess::~CoreProcess()
{
  cleanup();
#ifdef Q_OS_WIN
  closeWinJobObject();
#endif
}

void CoreProcess::onProcessReadyReadStandardOutput()
{
  if (m_process) {
    handleLogLines(m_process->readAllStandardOutput());
  }
}

void CoreProcess::onProcessReadyReadStandardError()
{
  if (m_process) {
    handleLogLines(m_process->readAllStandardError());
  }
}

void CoreProcess::daemonIpcClientConnected()
{
  applyLogLevel();
  m_daemonIpcClient->requestLogPath();
}

void CoreProcess::checkExistingProcess()
{
  qInfo("checking existing core");

  auto *client = new ipc::CoreIpcClient(this);
  connect(client, &ipc::CoreIpcClient::connected, this, [client] {
    qInfo("existing core has matching version, asking it to stop so GUI can take ownership");
    client->sendStop();
  });
  connect(client, &ipc::CoreIpcClient::versionMismatch, this, [client] {
    qInfo("existing core has mismatched version, asking it to stop");
    client->stopIncompatibleCore();
  });
  connect(client, &ipc::CoreIpcClient::serverShutdown, this, [this, client] {
    qInfo("existing core stopped successfully");
    client->deleteLater();
    setProcessState(ProcessState::RetryPending);
    m_retryTimer.setSingleShot(true);
    m_retryTimer.start(kRetryDelay);
  });
  connect(client, &ipc::CoreIpcClient::connectionFailed, this, [client] {
    qCritical("could not contact existing core");
    client->deleteLater();
  });
  client->connectToServer();
}

void CoreProcess::onProcessFinished(int exitCode, QProcess::ExitStatus status)
{
  using enum ProcessState;
  m_hasActiveFileTransfers = false;
  setConnectionState(ConnectionState::Disconnected);

  if (m_retryTimer.isActive()) {
    m_retryTimer.stop();
  }

  if (status == QProcess::NormalExit && exitCode != s_exitSuccess) {
    setProcessState(Stopped);
    if (exitCode == s_exitDuplicate) {
      checkExistingProcess();
      return;
    }
    qWarning("desktop process exited with code: %d", exitCode);
    return;
  }

  if (status == QProcess::CrashExit)
    qWarning("desktop process crashed with code: %d", exitCode);

  if (const auto wasStarted = m_processState == Started; wasStarted) {
    qDebug("desktop process was running, retrying in %d ms", kRetryDelay);
    setProcessState(RetryPending);
    m_retryTimer.setSingleShot(true);
    m_retryTimer.start(kRetryDelay);
  } else {
    setProcessState(Stopped);
  }
}

void CoreProcess::applyLogLevel()
{
  const auto processMode = Settings::value(Settings::Core::ProcessMode).value<Settings::ProcessMode>();
  if (processMode == ProcessMode::Service) {
    qDebug() << "setting daemon log level:" << Settings::logLevelText();
    m_daemonIpcClient->sendLogLevel(Settings::logLevelText());
  }
}

void CoreProcess::startForegroundProcess(const QStringList &args)
{
  using enum ProcessState;

  if (m_processState != Starting) {
    qCritical("not starting core desktop process, unexpected process state");
    return;
  }

  // only make quoted args for printing the command for convenience; so that the
  // core command can be easily copy/pasted to the terminal for testing.
  const auto quoted = makeQuotedArgs(m_appPath, args);
  qInfo("running command: %s", qPrintable(quoted));

#ifdef Q_OS_LINUX
  m_process->setChildProcessModifier([] {
    // the core process becomes orphaned when the gui process exits abruptly (e.g. with kill -9),
    // so ensure the os also kills the core when that happens to the gui.
    prctl(PR_SET_PDEATHSIG, SIGTERM);
  });
#endif

  m_process->start(m_appPath, args);

  if (m_process->waitForStarted()) {
#ifdef Q_OS_WIN
    attachToWinJobObject(m_process->processId());
#endif
    setProcessState(Started);
  } else {
    setProcessState(Stopped);
    Q_EMIT error(Error::StartFailed);
  }
}

void CoreProcess::startProcessFromDaemon()
{
  if (m_processState != ProcessState::Starting) {
    qCritical("not starting core process from daemon, unexpected process state");
    return;
  }
  disconnect(m_pendingDaemonCommand);

#ifdef Q_OS_WIN
  try {
    ArchDaemonWindows::start(QString::fromWCharArray(kWindowsServiceName));
  } catch (const std::exception &e) {
    qWarning("could not start the DeskSend service: %s", e.what());
    setProcessState(ProcessState::Stopped);
    setConnectionState(ConnectionState::Disconnected);
    Q_EMIT error(Error::StartFailed);
    return;
  }
#endif

  const auto configFile = Settings::settingsFile();
  qInfo("sending start to daemon (config file: %s)", qPrintable(configFile));

  auto sendStart = [this, configFile] {
    if (m_processState != ProcessState::Starting) {
      return;
    }
    m_daemonIpcClient->sendConfigFile(configFile);
    m_daemonIpcClient->sendStartProcess();
    connectCoreIpc(true);
  };

  if (m_daemonIpcClient->isConnected()) {
    sendStart();
  } else {
    m_pendingDaemonCommand =
        connect(m_daemonIpcClient, &ipc::DaemonIpcClient::connected, this, sendStart, Qt::SingleShotConnection);
    m_daemonIpcClient->connectToServer();
  }
}

void CoreProcess::stopForegroundProcess()
{
  if (m_processState != ProcessState::Stopping) {
    qCritical("not stopping core desktop process, unexpected process state");
    return;
  }

  if (!m_process || m_process->state() == QProcess::NotRunning) {
    setProcessState(ProcessState::Stopped);
    return;
  }

  qInfo("stopping core desktop process");
  if (m_coreIpcClient && m_coreIpcClient->isConnected()) {
    qDebug("sending stop command to core process");
    m_coreIpcClient->sendStop();

    // Fallback: if the core doesn't confirm shutdown via IPC within the
    // timeout, force-terminate it so we never hang in the Stopping state.
    QTimer::singleShot(kRetryDelay, this, [this, process = QPointer<QProcess>(m_process)] {
      if (!process || m_process != process.data() || m_processState != ProcessState::Stopping) {
        return;
      }

      qWarning("core process did not confirm graceful stop in time, forcing terminate");

      if (m_coreIpcClient) {
        m_coreIpcClient->disconnectFromServer();
        m_coreIpcClient->deleteLater();
        m_coreIpcClient = nullptr;
      }

      if (m_process && m_process->state() == QProcess::ProcessState::Running) {
#ifdef Q_OS_WIN
        m_process->kill();
#else
        m_process->terminate();
#endif
      }
    });
    return;
  }

  if (m_process->state() == QProcess::ProcessState::Running) {
    qDebug("process is running, terminating");
#ifdef Q_OS_WIN
    m_process->kill();
#else
    m_process->terminate();
#endif
  } else {
    qDebug("process is not running, skipping terminate");
  }
}

void CoreProcess::stopProcessFromDaemon()
{
  if (m_processState != ProcessState::Stopping) {
    qCritical("not stopping core process from daemon, unexpected process state");
    return;
  }
  disconnect(m_pendingDaemonCommand);

  auto sendStop = [this] {
    m_daemonIpcClient->sendStopProcess();
    if (m_processState == ProcessState::Stopping) {
      setProcessState(ProcessState::Stopped);
    }
  };

  if (m_daemonIpcClient->isConnected()) {
    sendStop();
  } else {
    m_pendingDaemonCommand =
        connect(m_daemonIpcClient, &ipc::DaemonIpcClient::connected, this, sendStop, Qt::SingleShotConnection);
    m_daemonIpcClient->connectToServer();
  }
}

void CoreProcess::handleLogLines(const QString &text)
{
  const auto lines = text.split(kLineSplitRegex);
  for (const auto &line : lines) {
    if (line.isEmpty()) {
      continue;
    }
    if (line.contains(QStringLiteral("FileDropBridge: activeTransfers=1"))) {
      m_hasActiveFileTransfers = true;
    } else if (line.contains(QStringLiteral("FileDropBridge: activeTransfers=0"))) {
      m_hasActiveFileTransfers = false;
    }

#if defined(Q_OS_MACOS)
    // HACK: macOS 10.13.4+ spamming error lines in logs making them
    // impossible to read and debug; giving users a red herring.
    if (line.contains("calling TIS/TSM in non-main thread environment")) {
      continue;
    }

    // the core process is not allowed to show the permission prompt
    // (called "notification permission") and the notification log line is emitted from
    // deep inside cocoa code in the core binary to stdout, so it can't be sent over
    // ipc from the core to the gui and instead the gui has to parse the core output.
    static const QString needle = "OSX Notification: ";
    if (line.contains(needle) && line.contains('|')) {
      const int delimiterPosition = line.indexOf('|');
      const int start = line.indexOf(needle);
      const QString title = line.mid(start + needle.length(), delimiterPosition - start - needle.length());
      const QString body = line.mid(delimiterPosition + 1, line.length() - delimiterPosition);
      if (!showOSXNotification(title, body)) {
        qDebug("osx notification was not shown");
      }
    }
#endif

    Q_EMIT logLine(line);
  }
}

void CoreProcess::start(std::optional<ProcessMode> processModeOption)
{
  if ((m_processState != ProcessState::Stopped && m_processState != ProcessState::RetryPending) ||
      (m_process && m_process->state() != QProcess::NotRunning)) {
    qDebug("waiting for the existing core process to finish");
    return;
  }

  if (m_mode == Settings::CoreMode::None) {
    qCritical("not starting core process, no core mode set");
    return;
  }

  const auto currentMode = Settings::value(Settings::Core::ProcessMode).value<ProcessMode>();
  const auto processMode = processModeOption.value_or(currentMode);
#ifdef Q_OS_WIN
  if (processMode == ProcessMode::Service) {
    try {
      if (!ArchMiscWindows::isProcessElevated()) {
        Q_EMIT error(Error::ServiceNeedsAdministrator);
        return;
      }
    } catch (const std::exception &e) {
      qWarning("could not check administrator permissions: %s", e.what());
      Q_EMIT error(Error::StartFailed);
      return;
    }
  }
#endif
  QMutexLocker locker(&m_processMutex);
  const auto coreMode = QVariant::fromValue(m_mode).toString().toLower();

  qInfo().noquote() << QString("starting %1 process (%2 mode)").arg(coreMode, processModeToString(processMode));

  setProcessState(ProcessState::Starting);

#ifdef Q_OS_MACOS
  requestOSXNotificationPermission();
#endif

  setConnectionState(ConnectionState::Connecting);

  m_restartAfterStop = false;
  if (processMode == ProcessMode::Desktop) {
    if (m_process) {
      disconnect(m_process, nullptr, this, nullptr);
      m_process->deleteLater();
    }
    m_process = new QProcess(this);
    connect(m_process, &QProcess::finished, this, [this, process = m_process](int code, QProcess::ExitStatus status) {
      if (m_process == process)
        onProcessFinished(code, status);
    });
    connect(
        m_process, &QProcess::readyReadStandardOutput, this, &CoreProcess::onProcessReadyReadStandardOutput,
        Qt::UniqueConnection
    );
    connect(
        m_process, &QProcess::readyReadStandardError, this, &CoreProcess::onProcessReadyReadStandardError,
        Qt::UniqueConnection
    );
  }

  QStringList args = {coreMode};

  if (m_mode == Settings::CoreMode::Server) {
    const auto [hasNeededPermissions, configFilename] = persistServerConfig();
    if (configFilename.isEmpty()) {
      qCritical("not starting core process, no server config file");
      setProcessState(ProcessState::Stopped);
      setConnectionState(ConnectionState::Disconnected);
      Q_EMIT error(Error::StartFailed);
      return;
    }
    if (!hasNeededPermissions) {
      setProcessState(ProcessState::Stopped);
      setConnectionState(ConnectionState::Disconnected);
      Q_EMIT error(Error::StartFailed);
      return;
    }
    qInfo("core config file: %s", qPrintable(configFilename));
  }

  qDebug().noquote() << "log level:" << Settings::logLevelText();

  if (Settings::value(Settings::Log::ToFile).toBool()) {
    const auto logFile = Settings::value(Settings::Log::File).toString();
    QDir(QFileInfo(logFile).absolutePath()).mkpath(".");
    qInfo().noquote() << "log file:" << logFile;
  }

  if (processMode == ProcessMode::Desktop) {
    startForegroundProcess(args);
    QTimer::singleShot(kRetryDelay, this, [this, process = QPointer<QProcess>(m_process)] {
      if (process && m_process == process.data() && m_processState == ProcessState::Started)
        connectCoreIpc(false);
    });
  } else if (processMode == ProcessMode::Service) {
    m_lastProcessMode = processMode;
    startProcessFromDaemon();
  }

  m_lastProcessMode = processMode;
}

void CoreProcess::connectCoreIpc(bool serviceStart)
{
  if (m_coreIpcClient) {
    m_coreIpcClient->disconnectFromServer();
    m_coreIpcClient->deleteLater();
    m_coreIpcClient = nullptr;
  }

  m_coreIpcClient = new ipc::CoreIpcClient(this);

  // queued so a modal dialog opened by a handler can't block readyRead and strand later messages
  connect(
      m_coreIpcClient, &ipc::CoreIpcClient::commandReceived, this,
      [this, client = m_coreIpcClient](const QString &command, const QString &args) {
        if (m_coreIpcClient == client && client->isConnected()) {
          onCoreIpcMessageReceived(command, args);
        }
      },
      Qt::QueuedConnection
  );
  connect(m_coreIpcClient, &ipc::CoreIpcClient::connected, this, [this, client = m_coreIpcClient, serviceStart] {
    qDebug("connected to core ipc server");
    if (m_coreIpcClient == client) {
      if (serviceStart && m_processState == ProcessState::Starting)
        setProcessState(ProcessState::Started);
      client->requestTransferPeers();
    }
  });
  connect(m_coreIpcClient, &ipc::CoreIpcClient::connectionFailed, this, [this, client = m_coreIpcClient, serviceStart] {
    if (m_coreIpcClient == client) {
      if (serviceStart && m_processState == ProcessState::Starting) {
        stop(ProcessMode::Service);
        Q_EMIT error(Error::StartFailed);
      } else {
        setConnectionState(ConnectionState::Disconnected);
      }
    }
    qWarning("failed to establish core ipc connection");
  }, Qt::QueuedConnection);
  connect(m_coreIpcClient, &ipc::CoreIpcClient::serverShutdown, this, [this, client = m_coreIpcClient] {
    qDebug("core ipc server shut down cleanly");
    client->deleteLater();
    if (m_coreIpcClient == client) {
      m_coreIpcClient = nullptr;
      setConnectionState(ConnectionState::Disconnected);
    }
  });

  m_coreIpcClient->connectToServer();
}

void CoreProcess::stop(std::optional<ProcessMode> processModeOption)
{
  QMutexLocker locker(&m_processMutex);
  m_restartAfterStop = false;
  m_retryTimer.stop();
  m_hasActiveFileTransfers = false;

  const auto currentMode = Settings::value(Settings::Core::ProcessMode).value<ProcessMode>();
  const auto processMode = processModeOption.value_or(m_lastProcessMode.value_or(currentMode));

  qInfo("stopping core process (%s mode)", qPrintable(processModeToString(processMode)));

  if (m_coreIpcClient && processMode != ProcessMode::Desktop) {
    m_coreIpcClient->disconnectFromServer();
    m_coreIpcClient->deleteLater();
    m_coreIpcClient = nullptr;
  }

  if (m_processState == ProcessState::Starting) {
    qDebug("core process is starting, cancelling");
    if (processMode == ProcessMode::Service) {
      disconnect(m_pendingDaemonCommand);
      if (m_daemonIpcClient->isConnected())
        m_daemonIpcClient->sendStopProcess();
    }
    setProcessState(ProcessState::Stopped);
  } else if (m_processState != ProcessState::Stopped) {
    setProcessState(ProcessState::Stopping);

    if (processMode == ProcessMode::Service) {
      stopProcessFromDaemon();
    } else if (processMode == ProcessMode::Desktop) {
      stopForegroundProcess();
    }

  } else {
    qWarning("core process already stopped");
  }

  setConnectionState(ConnectionState::Disconnected);
}

bool CoreProcess::switchMode(Settings::CoreMode next, const std::function<bool()> &confirmInterrupt)
{
  if (m_mode == next)
    return true;
  if (m_processState != ProcessState::Stopped) {
    if (hasActiveFileTransfers() && !confirmInterrupt())
      return false;
    stop(m_lastProcessMode);
  }
  setMode(next);
  return true;
}

void CoreProcess::restart()
{
  qDebug("restarting core process");

  if (m_processState == ProcessState::Stopping)
    return;
  // 切换桌面与服务模式时，应先停止当前实际运行的核心。
  stop(m_lastProcessMode);
  if (m_processState == ProcessState::Stopped)
    start();
  else
    m_restartAfterStop = true;
}

bool CoreProcess::stopServiceForExit()
{
  m_restartAfterStop = false;
  m_retryTimer.stop();
#ifdef Q_OS_WIN
  if (Settings::isPortableMode()) {
    return true;
  }

  disconnect(m_pendingDaemonCommand);
  if (m_lastProcessMode == ProcessMode::Service) {
    setProcessState(ProcessState::Stopping);
  }
  if (m_daemonIpcClient->isConnected()) {
    m_daemonIpcClient->sendStopProcess();
    m_daemonIpcClient->flush(500);
  }
  m_daemonIpcClient->disconnectFromServer();
  try {
    ArchDaemonWindows::stop(QString::fromWCharArray(kWindowsServiceName));
  } catch (const std::exception &e) {
    qWarning("could not stop the DeskSend service: %s", e.what());
    return false;
  }
#endif
  return true;
}

void CoreProcess::cleanup()
{
  m_restartAfterStop = false;
  m_retryTimer.stop();

  const auto isDesktop = Settings::value(Settings::Core::ProcessMode).value<ProcessMode>() == ProcessMode::Desktop;
  const bool hasChildProcess = m_process && m_process->state() != QProcess::NotRunning;
  if (!isDesktop && !hasChildProcess) {
    return;
  }

  if (!hasChildProcess && !m_coreIpcClient && m_processState == ProcessState::Stopped &&
      m_connectionState == ConnectionState::Disconnected) {
    return;
  }

  qInfo("cleaning up core process");

  if (m_process) {
    disconnect(m_process, nullptr, this, nullptr);
  }

  if (hasChildProcess) {
    bool shouldWaitForGracefulExit = m_processState == ProcessState::Stopping;
    if (m_coreIpcClient && m_coreIpcClient->isConnected()) {
      qDebug("sending synchronous stop to core process");
      m_coreIpcClient->sendStop();
      m_coreIpcClient->flush(500);
      shouldWaitForGracefulExit = true;
    }

    if (!shouldWaitForGracefulExit) {
      qDebug("killing core process without active ipc");
      m_process->kill();
      m_process->waitForFinished(1000);
    } else if (!m_process->waitForFinished(2000)) {
      qWarning("core process did not exit gracefully during cleanup, forcing kill");
      m_process->kill();
      m_process->waitForFinished(1000);
    }
  }

  if (m_coreIpcClient) {
    disconnect(m_coreIpcClient, nullptr, this, nullptr);
    m_coreIpcClient->disconnectFromServer();
    m_coreIpcClient->deleteLater();
    m_coreIpcClient = nullptr;
  }

  m_hasActiveFileTransfers = false;
  setProcessState(ProcessState::Stopped);
  setConnectionState(ConnectionState::Disconnected);
}

#ifdef Q_OS_WIN
bool CoreProcess::attachToWinJobObject(qint64 pid)
{
  if (pid <= 0) {
    return false;
  }

  if (!m_winJobHandle) {
    HANDLE job = CreateJobObjectW(nullptr, nullptr);
    if (!job) {
      qWarning("failed to create Windows job object (error %lu)", GetLastError());
      return false;
    }
    JOBOBJECT_EXTENDED_LIMIT_INFORMATION info = {};
    info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
    if (!SetInformationJobObject(job, JobObjectExtendedLimitInformation, &info, sizeof(info))) {
      qWarning("failed to configure Windows job object (error %lu)", GetLastError());
      CloseHandle(job);
      return false;
    }
    m_winJobHandle = job;
  }

  HANDLE childProcess = OpenProcess(PROCESS_SET_QUOTA | PROCESS_TERMINATE, FALSE, static_cast<DWORD>(pid));
  if (!childProcess) {
    qWarning("failed to open core process %lld for job assignment (error %lu)", pid, GetLastError());
    return false;
  }

  const bool assigned = AssignProcessToJobObject(static_cast<HANDLE>(m_winJobHandle), childProcess) != FALSE;
  if (!assigned) {
    DWORD exitCode = 0;
    if (GetExitCodeProcess(childProcess, &exitCode) && exitCode == STILL_ACTIVE) {
      qWarning("failed to assign core process %lld to job object (error %lu)", pid, GetLastError());
    }
  }
  CloseHandle(childProcess);
  return assigned;
}

void CoreProcess::closeWinJobObject()
{
  if (m_winJobHandle) {
    CloseHandle(static_cast<HANDLE>(m_winJobHandle));
    m_winJobHandle = nullptr;
  }
}
#endif

QPair<bool, QString> CoreProcess::persistServerConfig() const
{
  if (Settings::value(Settings::Server::ExternalConfig).toBool()) {
    return {Settings::isServerConfigFileReadable(), Settings::value(Settings::Server::ExternalConfigFile).toString()};
  }

  const auto configFilePath = Settings::defaultValue(Settings::Server::ExternalConfigFile).toString();
  QFile configFile(configFilePath);
  if (!configFile.open(QIODevice::WriteOnly | QIODevice::Truncate)) {
    qWarning() << "failed to open core config file for write:" << configFilePath;
    return {false, configFile.fileName()};
  }

  m_serverConfig.save(configFile);
  configFile.close();
  return {Settings::isServerConfigFileReadable(), configFile.fileName()};
}

ipc::SendFilesResult CoreProcess::sendFiles(const QString &targetPeer, const QStringList &paths)
{
  if (!m_coreIpcClient || m_connectionState != ConnectionState::Connected || !m_transferPeers.contains(targetPeer)) {
    return ipc::SendFilesResult::Failed;
  }
  return m_coreIpcClient->sendFiles(targetPeer, paths);
}

void CoreProcess::setTransferPeers(const QStringList &peers)
{
  if (m_transferPeers != peers) {
    m_transferPeers = peers;
    Q_EMIT transferPeersChanged(m_transferPeers);
  }
}

void CoreProcess::setConnectionState(ConnectionState state)
{
  const bool changed = m_connectionState != state;
  m_connectionState = state;
  if (state != ConnectionState::Connected) {
    setTransferPeers({});
  }
  if (changed) {
    Q_EMIT connectionStateChanged(state);
    if (state == ConnectionState::Connected && m_coreIpcClient) {
      m_coreIpcClient->requestTransferPeers();
    }
  }
}

void CoreProcess::setProcessState(ProcessState state)
{
  if (m_processState == state) {
    return;
  }

  qDebug(
      "core process state changed: %s -> %s", //
      qPrintable(processStateToString(m_processState)), qPrintable(processStateToString(state))
  );
  m_processState = state;
  Q_EMIT processStateChanged(state);
  // 退出回调返回后再启动，避免重入 stop() 持有的互斥锁。
  if (state == ProcessState::Stopped && m_restartAfterStop) {
    QTimer::singleShot(0, this, [this] {
      if (m_restartAfterStop && m_processState == ProcessState::Stopped) {
        m_restartAfterStop = false;
        start();
      }
    });
  }
}

void CoreProcess::onCoreIpcMessageReceived(const QString &command, const QString &args)
{
  if (command == "connectionState") {
    const auto metaEnum = QMetaEnum::fromType<ConnectionState>();
    bool ok = false;
    const auto state = static_cast<ConnectionState>(metaEnum.keyToValue(args.toUtf8().constData(), &ok));
    if (!ok) {
      qWarning("core ipc got unknown connection state: %s", args.toUtf8().constData());
      return;
    }
    setConnectionState(state);
  } else if (command == QStringLiteral("transferPeers")) {
    if (m_connectionState != ConnectionState::Connected) {
      return;
    }
    const auto decoded = args.size() < 128 * 1024
                             ? QByteArray::fromBase64Encoding(args.toLatin1(), QByteArray::AbortOnBase64DecodingErrors)
                             : QByteArray::FromBase64Result{};
    const auto json = !args.isEmpty() && decoded ? QJsonDocument::fromJson(decoded.decoded) : QJsonDocument{};
    QStringList peers;
    if (!json.isArray()) {
      qWarning("invalid transfer peers IPC payload");
    } else {
      for (const auto &value : json.array()) {
        const auto peer = value.toString();
        if (peer.isEmpty() || peer.contains(QChar::Null) || peers.contains(peer)) {
          peers.clear();
          qWarning("invalid peer entry in transfer peers IPC payload");
          break;
        }
        peers.append(peer);
      }
    }
    setTransferPeers(peers);
  } else if (command == QStringLiteral("error") && args == QStringLiteral("sendFilesFailed")) {
    Q_EMIT sendFilesFailed();
  } else if (command == "connectedClients") {
    const auto clients = args.isEmpty() ? QStringList() : args.split(",");
    Q_EMIT connectedClientsChanged(clients);
  } else if (command == "secureSocket") {
    Q_EMIT secureSocket(true);
    if (args != m_secureSocketVersion) {
      m_secureSocketVersion = args;
      Q_EMIT securityLevelChanged(args);
    }
  } else if (command == "unrecognisedClient") {
    Q_EMIT unrecognisedClient(args);
  } else if (command == "connectionRefused") {
    const auto metaEnum = QMetaEnum::fromType<deskflow::core::ConnectionRefusal>();
    bool ok = false;
    const auto reason =
        static_cast<deskflow::core::ConnectionRefusal>(metaEnum.keyToValue(args.toUtf8().constData(), &ok));
    if (ok) {
      Q_EMIT connectionRefused(reason);
    } else {
      qWarning("core ipc got unknown connection refusal: %s", args.toUtf8().constData());
    }
  } else if (command == "retryIn") {
    Q_EMIT retryIn(args.toInt());
  } else if (command == "peerFingerprint") {
    Q_EMIT peerFingerprint(args);
  } else if (command == "missingKeyboardLayouts") {
    Q_EMIT missingKeyboardLayouts(args);
  } else if (command == QStringLiteral("activeTransfers")) {
    m_hasActiveFileTransfers = (args == QLatin1String("1"));
  }
}

bool CoreProcess::checkSecureSocket(const QString &line)
{
  static const QString tlsCheckString = "network encryption protocol: ";
  const auto index = line.indexOf(tlsCheckString, 0, Qt::CaseInsensitive);
  if (index == -1) {
    return false;
  }

  Q_EMIT secureSocket(true);
  if (const auto ssv = line.mid(index + tlsCheckString.size()); ssv != m_secureSocketVersion) {
    m_secureSocketVersion = ssv;
    Q_EMIT securityLevelChanged(ssv);
  }

  return true;
}

QString CoreProcess::correctedAddress(const QString &address) const
{
  return wrapIpv6(address.simplified());
}

void CoreProcess::setupDaemonLogTail(const QString &logPath)
{
  qDebug() << "daemon log path:" << logPath;

  if (QFileInfo logFile(logPath); !logFile.isFile()) {
    auto file = QFile(logPath);
    if (!file.open(QFile::ReadWrite)) {
      qCritical() << "daemon log path file can not be written:" << logPath;
      return;
    }
    file.write(""); // Create an empty file
  }

  if (m_daemonFileTail) {
    m_daemonFileTail->setWatchedFile(logPath);
  } else {
    m_daemonFileTail = new FileTail(logPath, this);
    connect(m_daemonFileTail, &FileTail::newLine, this, &CoreProcess::handleLogLines);
  }
}

void CoreProcess::clearSettings()
{
  const auto processMode = Settings::value(Settings::Core::ProcessMode).value<ProcessMode>();
  if (processMode == ProcessMode::Desktop) {
    qDebug("no core settings to clear in desktop mode");
    return;
  }

  if (processMode != ProcessMode::Service) {
    qCritical("not clearing core settings, unexpected process mode");
    return;
  }

  qInfo("clearing core settings through daemon");
  m_daemonIpcClient->sendClearSettings();
}

void CoreProcess::retryDaemon()
{
  m_daemonIpcClient->connectToServer();
}

} // namespace deskflow::gui
