// ======================
// Zablind Call Service Auto-Start
// ======================

const { spawn } = require('child_process');
const path = require('path');
const fs = require('fs');

const CONFIG = require('../config.js');

let callServiceProcess = null;
let callServiceStarted = false;
let isAppQuitting = false;
let restartTimeout = null;

const debugLog = (msg) => {
  try {
    const os = require('os');
    const path = require('path');
    fs.appendFileSync(path.join(os.tmpdir(), 'call_service_debug.log'), `[${new Date().toISOString()}] ${msg}\n`, 'utf8');
  } catch (e) {}
};

// Top level debug log
try {
  const os = require('os');
  fs.appendFileSync(path.join(os.tmpdir(), 'call_service_top_level.log'), `[${new Date().toISOString()}] call-service.js loaded! process.type=${process.type}, hasApp=${!!(require('electron') && require('electron').app)}\n`, 'utf8');
} catch (e) {
  try {
    const os = require('os');
    fs.appendFileSync(path.join(os.tmpdir(), 'call_service_top_level.log'), `[${new Date().toISOString()}] top level error: ${e.message}\n${e.stack}\n`, 'utf8');
  } catch (err) {}
}

/**
 * Setup process event handlers (stdout, stderr, exit, error)
 */
function setupProcessHandlers() {
  if (!callServiceProcess) return;

  // Log output for debugging (optional)
  callServiceProcess.stdout.on('data', (data) => {
    // Only log important messages to avoid spam
    const output = data.toString();
    if (output.includes('[ERROR]') || output.includes('[INCOMING CALL]') || output.includes('Hotkeys registered')) {
      console.log(`[CALL-SERVICE] ${output.trim()}`);
    }
  });

  callServiceProcess.stderr.on('data', (data) => {
    console.error(`[CALL-SERVICE] ${data.toString().trim()}`);
  });

  callServiceProcess.on('exit', (code, signal) => {
    console.log(`[CALL-SERVICE] Process exited with code ${code}, signal ${signal}`);
    callServiceStarted = false;
    callServiceProcess = null;
    
    // Optionally restart after a delay if it crashed
    if (code !== 0 && code !== null) {
      console.log('[CALL-SERVICE] Service crashed, will not auto-restart');
    }
  });

  callServiceProcess.on('error', (error) => {
    console.error(`[CALL-SERVICE] Failed to start: ${error.message}`);
    callServiceStarted = false;
    callServiceProcess = null;
  });
}

/**
 * Start the Zablind Call Service (Python script or executable)
 * This runs in the background to handle call shortcuts
 * Priority: 1. Executable (no Python needed), 2. Python script (requires Python)
 */
function startCallService() {
  debugLog('startCallService initialized');

  // Prevent multiple instances
  if (callServiceStarted) {
    debugLog('Service already started, skipping...');
    return;
  }

  try {
    debugLog(`__dirname: ${__dirname}`);
    debugLog(`process.resourcesPath: ${process.resourcesPath}`);

    // Get the path to zablind_call directory
    let zablindCallPath = process.env.ZABLIND_CALL_PATH || null;
    
    // Construct default writable path on disk outside app.asar
    let defaultCallPath = null;
    if (process.env.LOCALAPPDATA) {
      defaultCallPath = path.join(process.env.LOCALAPPDATA, 'Programs/zablind_call');
    } else {
      defaultCallPath = path.join(process.env.USERPROFILE || process.env.HOME || '', 'AppData/Local/Programs/zablind_call');
    }
    
    // Strategy 2: Try relative paths from current location
    if (!zablindCallPath) {
      const possiblePaths = [
        defaultCallPath,
        process.resourcesPath ? path.join(process.resourcesPath, '../../zablind_call') : null,
        process.resourcesPath ? path.join(process.resourcesPath, '../zablind_call') : null,
        path.join('c:/Projects/zablind/zablind_call'),
        path.join(process.env.USERPROFILE || process.env.HOME || '', 'zablind/zablind_call'),
      ].filter(Boolean);

      for (const possiblePath of possiblePaths) {
        if (possiblePath && fs.existsSync(possiblePath)) {
          zablindCallPath = possiblePath;
          break;
        }
      }
    }

    // If still not found, use default path
    if (!zablindCallPath) {
      zablindCallPath = defaultCallPath;
    }

    // Automatically extract ZablindCallHandler.exe from app.asar if present
    const sourceExe = path.join(__dirname, '../bin/ZablindCallHandler.exe');
    const targetExe = path.join(zablindCallPath, 'ZablindCallHandler.exe');

    debugLog(`sourceExe: ${sourceExe}`);
    debugLog(`targetExe: ${targetExe}`);
    debugLog(`sourceExists: ${fs.existsSync(sourceExe)}`);

    if (fs.existsSync(sourceExe)) {
      try {
        if (!fs.existsSync(zablindCallPath)) {
          debugLog(`Creating directory: ${zablindCallPath}`);
          fs.mkdirSync(zablindCallPath, { recursive: true });
        }

        let shouldExtract = false;
        if (!fs.existsSync(targetExe)) {
          shouldExtract = true;
        } else {
          // Compare size of source and target to overwrite outdated version
          const sourceStats = fs.statSync(sourceExe);
          const targetStats = fs.statSync(targetExe);
          debugLog(`Source size: ${sourceStats.size}, Target size: ${targetStats.size}`);
          if (sourceStats.size !== targetStats.size) {
            shouldExtract = true;
            debugLog('Call handler executable size mismatch, re-extracting...');
          }
        }

        if (shouldExtract) {
          debugLog(`Extracting Call Handler from ASAR to: ${targetExe}`);
          const buffer = fs.readFileSync(sourceExe);
          fs.writeFileSync(targetExe, buffer);
          debugLog(`Extraction successful!`);
        } else {
          debugLog('No extraction needed (file already up to date)');
        }
      } catch (extractError) {
        debugLog(`Error extracting executable: ${extractError.message}\n${extractError.stack}`);
        console.error('[CALL-SERVICE] Error extracting executable from ASAR:', extractError);
      }
    } else {
      debugLog('sourceExe does not exist!');
    }

    console.log(`[CALL-SERVICE] Found zablind_call directory: ${zablindCallPath}`);

    // PRIORITY 1: Check for executable (ZablindCallHandler.exe) - no Python needed!
    // Detect system architecture to find the right executable
    const os = require('os');
    const arch = os.arch().toLowerCase();
    let archSuffix = '';
    
    // Map Node.js arch to executable suffix
    if (arch === 'arm64' || arch === 'aarch64') {
      archSuffix = '_ARM64';
      console.log('[CALL-SERVICE] Detected ARM64 architecture');
    } else if (arch === 'x64' || arch === 'amd64') {
      archSuffix = '_x64';
      console.log('[CALL-SERVICE] Detected x64 architecture');
    } else if (arch === 'ia32' || arch === 'x32') {
      archSuffix = '_x86';
      console.log('[CALL-SERVICE] Detected x86 architecture');
    } else {
      console.log(`[CALL-SERVICE] Unknown architecture: ${arch}, trying generic executable`);
    }
    
    // Try architecture-specific executable first, then universal x86, then generic
    const exePaths = [
      // Architecture-specific in dist folder
      path.join(zablindCallPath, 'dist', `ZablindCallHandler${archSuffix}.exe`),
      // Universal x86 in dist folder
      path.join(zablindCallPath, 'dist', 'ZablindCallHandler_x86.exe'),
      // Generic in dist folder
      path.join(zablindCallPath, 'dist', 'ZablindCallHandler.exe'),
      // Architecture-specific in root
      path.join(zablindCallPath, `ZablindCallHandler${archSuffix}.exe`),
      // Universal x86 in root
      path.join(zablindCallPath, 'ZablindCallHandler_x86.exe'),
      // Generic in root
      path.join(zablindCallPath, 'ZablindCallHandler.exe'),
    ];
    
    let finalExePath = null;
    debugLog(`Checking executable paths: ${JSON.stringify(exePaths)}`);
    for (const exePath of exePaths) {
      if (fs.existsSync(exePath)) {
        finalExePath = exePath;
        break;
      }
    }
    
    // Configure isolated temp environment for child processes (prevents PyInstaller DLL load errors)
    const customTempPath = path.join(zablindCallPath, 'temp');
    try {
      if (!fs.existsSync(customTempPath)) {
        fs.mkdirSync(customTempPath, { recursive: true });
      }
    } catch (e) {
      debugLog(`Error creating custom temp directory: ${e.message}`);
    }
    
    // Normalize and override all case variations of TEMP and TMP to avoid duplicates on Windows
    // Also remove PyInstaller extraction environment variables (like _MEIPASS) to prevent loader errors
    const childEnv = Object.assign({}, process.env);
    for (const key of Object.keys(childEnv)) {
      const upperKey = key.toUpperCase();
      if (upperKey === 'TEMP' || upperKey === 'TMP' || upperKey.startsWith('_MEIPASS') || upperKey.startsWith('_MEI') || upperKey.startsWith('_PYI') || upperKey === 'TCL_LIBRARY' || upperKey === 'TK_LIBRARY') {
        delete childEnv[key];
      }
    }
    childEnv['TEMP'] = customTempPath;
    childEnv['TMP'] = customTempPath;

    // Clean PATH variable from any _MEI temporary paths to prevent LoadLibrary DLL search conflicts
    let pathKey = null;
    for (const key of Object.keys(childEnv)) {
      if (key.toUpperCase() === 'PATH') {
        pathKey = key;
        break;
      }
    }
    if (pathKey && childEnv[pathKey]) {
      const pathSep = process.platform === 'win32' ? ';' : ':';
      childEnv[pathKey] = childEnv[pathKey].split(pathSep)
        .filter(p => !p.includes('_MEI'))
        .join(pathSep);
    }

    if (finalExePath) {
      console.log(`[CALL-SERVICE] Found executable: ${finalExePath}`);
      console.log('[CALL-SERVICE] Using executable (no Python required)');
      
      if (CONFIG.showCallHandlerConsole) {
        // Use cmd.exe /c start to spawn in a new visible console window with its own working stdout/stderr
        debugLog(`Spawning executable with visible console: ${finalExePath} parent_pid=${process.pid}`);
        callServiceProcess = spawn('cmd.exe', [
          '/c',
          'start',
          'Zablind Call Handler Debug Window',
          finalExePath,
          process.pid.toString()
        ], {
          cwd: path.dirname(finalExePath),
          detached: true,
          stdio: 'ignore',
          env: childEnv
        });
      } else {
        debugLog(`Spawning executable windowless: ${finalExePath} parent_pid=${process.pid}`);
        callServiceProcess = spawn(finalExePath, [process.pid.toString()], {
          cwd: path.dirname(finalExePath),
          detached: true,
          stdio: ['ignore', 'pipe', 'pipe'],
          windowsHide: true,
          env: childEnv
        });
      }

      if (callServiceProcess.stdout) {
        callServiceProcess.stdout.on('data', (data) => {
          debugLog(`[EXE-STDOUT] ${data.toString().trim()}`);
        });
      }

      if (callServiceProcess.stderr) {
        callServiceProcess.stderr.on('data', (data) => {
          debugLog(`[EXE-STDERR] ${data.toString().trim()}`);
        });
      }

      callServiceProcess.on('exit', (code, signal) => {
        debugLog(`[EXE-EXIT] Process exited with code ${code}, signal ${signal}`);
        callServiceStarted = false;
        callServiceProcess = null;

        if (code === 0) {
          debugLog('[CALL-SERVICE] Process exited cleanly (or another instance is already running). No auto-restart needed.');
          return;
        }

        if (!isAppQuitting) {
          debugLog('[CALL-SERVICE] Service crashed abnormally, scheduling single retry in 10 seconds...');
          if (restartTimeout) clearTimeout(restartTimeout);
          restartTimeout = setTimeout(() => {
            if (!callServiceStarted && !isAppQuitting) {
              debugLog('[CALL-SERVICE] Retrying Call Handler start...');
              startCallService();
            }
          }, 10000);
        }
      });

      callServiceProcess.on('error', (err) => {
        debugLog(`[EXE-ERROR] Process error: ${err.message}`);
        callServiceStarted = false;
        callServiceProcess = null;
      });

      callServiceProcess.unref();
      
      callServiceStarted = true;
      console.log('[CALL-SERVICE] Call service started successfully (executable)');
      console.log('[CALL-SERVICE] PID:', callServiceProcess.pid);
      debugLog(`Spawned process PID: ${callServiceProcess.pid}`);
      return;
    }

    // PRIORITY 2: Try Python script (requires Python installed)
    debugLog(`Executable not found, checking Python script fallback...`);
    const pythonScriptPath = path.join(zablindCallPath, 'main.py');
    
    if (!fs.existsSync(pythonScriptPath)) {
      console.warn('[CALL-SERVICE] Could not find main.py or executable');
      console.warn('[CALL-SERVICE] Expected files:');
      console.warn(`  - ${pythonScriptPath}`);
      console.warn(`  - ${exePath}`);
      console.warn('[CALL-SERVICE] Solutions:');
      console.warn('  1. Build executable: cd zablind_call && build_exe.bat');
      console.warn('  2. Install Python and ensure main.py exists');
      return;
    }

    console.log(`[CALL-SERVICE] Found Python script: ${pythonScriptPath}`);

    // Check if Python is available
    const pythonCommands = ['python', 'python3', 'py'];
    let pythonCmd = null;

    for (const cmd of pythonCommands) {
      try {
        // Try to find Python in PATH
        const { execSync } = require('child_process');
        execSync(`${cmd} --version`, { stdio: 'ignore' });
        pythonCmd = cmd;
        break;
      } catch (e) {
        // Try next command
        continue;
      }
    }

    if (!pythonCmd) {
      console.error('[CALL-SERVICE] ============================================');
      console.error('[CALL-SERVICE] Python not found in PATH!');
      console.error('[CALL-SERVICE] ============================================');
      console.error('[CALL-SERVICE] Solutions:');
      console.error('[CALL-SERVICE]   1. Install Python from https://www.python.org/downloads/');
      console.error('[CALL-SERVICE]      (Make sure to check "Add Python to PATH" during installation)');
      console.error('[CALL-SERVICE]   2. OR build executable (no Python needed):');
      console.error(`[CALL-SERVICE]      cd "${zablindCallPath}"`);
      console.error('[CALL-SERVICE]      build_exe.bat');
      console.error('[CALL-SERVICE]      (Then place dist/ZablindCallHandler.exe in zablind_call directory)');
      console.error('[CALL-SERVICE] ============================================');
      return;
    }

    // Spawn the Python process
    if (CONFIG.showCallHandlerConsole) {
      callServiceProcess = spawn('cmd.exe', [
        '/c',
        'start',
        'Zablind Call Handler Debug Window',
        pythonCmd,
        pythonScriptPath,
        process.pid.toString()
      ], {
        cwd: zablindCallPath,
        detached: true,
        stdio: 'ignore',
        env: childEnv
      });
    } else {
      callServiceProcess = spawn(pythonCmd, [pythonScriptPath, process.pid.toString()], {
        cwd: zablindCallPath,
        detached: true,
        stdio: 'ignore',
        windowsHide: true,
        env: childEnv
      });
    }
    callServiceProcess.unref();

    callServiceStarted = true;
    console.log('[CALL-SERVICE] Call service started successfully (Python script)');
    console.log('[CALL-SERVICE] PID:', callServiceProcess.pid);

  } catch (error) {
    debugLog(`Critical error in startCallService: ${error.message}\n${error.stack}`);
    console.error('[CALL-SERVICE] Error starting call service:', error);
    callServiceStarted = false;
  }
}

/**
 * Stop local call-service watcher state on app quit.
 * Do NOT force-kill ZablindCallHandler.exe here: during Zalo self-updates
 * (relaunch / NSIS quitAndInstall), the handler must remain alive so it can
 * wait for the updater to finish and re-patch the newly installed Zalo version.
 * When the user truly closes Zalo, ZablindCallHandler exits automatically after
 * its 15s grace period (or immediately on explicit "Quit Zalo Completely").
 */
function stopCallService(forceKill = false) {
  isAppQuitting = true;
  if (restartTimeout) {
    clearTimeout(restartTimeout);
    restartTimeout = null;
  }
  if (callServiceProcess) {
    if (forceKill) {
      console.log('[CALL-SERVICE] Force stopping call service...');
      try {
        callServiceProcess.kill();
      } catch (e) {}
    } else {
      console.log('[CALL-SERVICE] Detaching call service on Zalo exit (allowing update auto-repatch)...');
    }
    callServiceProcess = null;
    callServiceStarted = false;
  }
}

function isBlockedZaloUpdaterCommand(command, args = []) {
  try {
    const cmdStr = String(command || '').toLowerCase();
    const argStr = Array.isArray(args) ? args.join(' ').toLowerCase() : String(args || '').toLowerCase();
    const combined = `${cmdStr} ${argStr}`;
    const base = path.basename(cmdStr);

    if (base === 'update.exe' && combined.includes('update_meta.json')) return true;
    if (combined.includes('zalo-updater') && combined.includes('installer.exe')) return true;
    if (combined.includes('zalosetup') && combined.includes('.exe')) return true;
  } catch (e) {}
  return false;
}

function setupZaloUpdateBlocker(electronMod, childProcessMod = require('child_process')) {
  if (!CONFIG || CONFIG.blockZaloAutoUpdate === false) return false;

  const { EventEmitter } = require('events');

  // 1. Intercept electron.net.request to answer /api/login/chkUpdate with error_code 1001 ("no new version")
  try {
    const netMod = electronMod && electronMod.net;
    if (netMod && typeof netMod.request === 'function' && !netMod.__zablindUpdateBlocked) {
      const origNetRequest = netMod.request.bind(netMod);
      netMod.__zablindUpdateBlocked = true;

      netMod.request = function patchedNetRequest(options, callback) {
        const reqUrl = typeof options === 'string'
          ? options
          : (options && (options.url || `${options.protocol || 'https:'}//${options.hostname || options.host || ''}${options.path || ''}`)) || '';

        if (typeof reqUrl === 'string' && reqUrl.includes('/api/login/chkUpdate')) {
          debugLog(`[UPDATE-BLOCK] Intercepted chkUpdate request: ${reqUrl}`);
          const fakeReq = new EventEmitter();
          fakeReq.setHeader = () => {};
          fakeReq.getHeader = () => undefined;
          fakeReq.removeHeader = () => {};
          fakeReq.write = () => true;
          fakeReq.abort = () => {};
          fakeReq.end = () => {
            process.nextTick(() => {
              const fakeRes = new EventEmitter();
              fakeRes.statusCode = 200;
              fakeRes.statusMessage = 'OK';
              fakeRes.headers = { 'content-type': 'application/json' };
              fakeRes.setEncoding = () => {};
              if (typeof callback === 'function') callback(fakeRes);
              fakeReq.emit('response', fakeRes);
              process.nextTick(() => {
                fakeRes.emit('data', '{"error_code":1001,"error_message":"Update blocked by Zablind"}');
                fakeRes.emit('end');
              });
            });
          };
          return fakeReq;
        }
        return origNetRequest(options, callback);
      };
      debugLog('[UPDATE-BLOCK] electron.net.request chkUpdate blocker active');
    }
  } catch (e) {
    debugLog(`[UPDATE-BLOCK] Failed to patch electron.net.request: ${e.message}`);
  }

  // 2. Intercept child_process.spawn / execFile if Zalo tries to execute Update.exe or zalo-updater installer.exe
  try {
    if (childProcessMod && !childProcessMod.__zablindUpdateBlocked) {
      childProcessMod.__zablindUpdateBlocked = true;
      const origSpawn = childProcessMod.spawn;
      const origExecFile = childProcessMod.execFile;

      childProcessMod.spawn = function patchedSpawn(command, args, options) {
        if (isBlockedZaloUpdaterCommand(command, args)) {
          debugLog(`[UPDATE-BLOCK] Blocked updater spawn: ${command} ${(Array.isArray(args) ? args.join(' ') : '')}`);
          const fakeProc = new EventEmitter();
          fakeProc.pid = 0;
          fakeProc.killed = true;
          fakeProc.stdout = null;
          fakeProc.stderr = null;
          fakeProc.stdin = null;
          fakeProc.unref = () => fakeProc;
          fakeProc.kill = () => true;
          process.nextTick(() => fakeProc.emit('exit', 0, null));
          return fakeProc;
        }
        return origSpawn.apply(this, arguments);
      };

      if (typeof origExecFile === 'function') {
        childProcessMod.execFile = function patchedExecFile(file, args, options, callback) {
          const argList = Array.isArray(args) ? args : [];
          if (isBlockedZaloUpdaterCommand(file, argList)) {
            debugLog(`[UPDATE-BLOCK] Blocked updater execFile: ${file}`);
            const cb = typeof args === 'function' ? args : (typeof options === 'function' ? options : callback);
            const fakeProc = new EventEmitter();
            fakeProc.pid = 0;
            fakeProc.kill = () => true;
            process.nextTick(() => {
              if (typeof cb === 'function') cb(new Error('Blocked by Zablind'), '', '');
              fakeProc.emit('exit', 1, null);
            });
            return fakeProc;
          }
          return origExecFile.apply(this, arguments);
        };
      }
      debugLog('[UPDATE-BLOCK] child_process updater blocker active');
    }
  } catch (e) {
    debugLog(`[UPDATE-BLOCK] Failed to patch child_process: ${e.message}`);
  }

  // 3. Cancel any renderer/session chkUpdate request on defaultSession when ready
  try {
    if (electronMod && electronMod.app && typeof electronMod.app.whenReady === 'function') {
      electronMod.app.whenReady().then(() => {
        try {
          if (electronMod.session && electronMod.session.defaultSession && electronMod.session.defaultSession.webRequest) {
            electronMod.session.defaultSession.webRequest.onBeforeRequest(
              { urls: ['*://*/api/login/chkUpdate*'] },
              (details, cb) => {
                debugLog(`[UPDATE-BLOCK] Cancelled session webRequest: ${details.url}`);
                cb({ cancel: true });
              }
            );
          }
        } catch (e) {}
      }).catch(() => {});
    }
  } catch (e) {}

  return true;
}

function setupZaloPerformanceTweaks(electronMod) {
  try {
    const app = electronMod && electronMod.app;
    if (app && app.commandLine && typeof app.commandLine.appendSwitch === 'function') {
      const switches = [
        ['disable-breakpad'],
        ['disable-crash-reporter'],
        ['disable-component-update'],
        ['disable-domain-reliability'],
        ['no-pings'],
        ['disable-gpu-shader-disk-cache'],
        ['process-per-site'],
        ['renderer-process-limit', '2'],
        ['disk-cache-size', '33554432'],
        ['media-cache-size', '16777216'],
        ['js-flags', '--max-old-space-size=384 --optimize-for-size'],
      ];
      for (const sw of switches) {
        try {
          if (sw.length === 2) app.commandLine.appendSwitch(sw[0], sw[1]);
          else app.commandLine.appendSwitch(sw[0]);
        } catch (e) {}
      }
      debugLog('[PERF] Chromium low-overhead & RAM-saver switches applied');
    }
  } catch (e) {
    debugLog(`[PERF] Error applying Chromium switches: ${e.message}`);
  }
}

function setupWindowPerformance(win) {
  if (!win || !win.webContents || win.webContents.__zablindPerfSetup) return;
  win.webContents.__zablindPerfSetup = true;

  const injectLowLagCSS = () => {
    try {
      const url = win.webContents.getURL() || '';
      if (!url || url.startsWith('devtools://') || url.startsWith('chrome-devtools://')) return;
      win.webContents.insertCSS(`
        *, *::before, *::after {
          transition-duration: 0.01ms !important;
          animation-duration: 0.01ms !important;
          animation-iteration-count: 1 !important;
          scroll-behavior: auto !important;
        }
      `).catch(() => {});
    } catch (e) {}
  };

  if (!win.webContents.isLoading() && win.webContents.getURL()) {
    injectLowLagCSS();
  }
  win.webContents.on('dom-ready', injectLowLagCSS);
}

// Auto-start when module is loaded (ONLY in Electron main process)
if (process.type === 'browser') {
  const electronMod = require('electron');
  setupZaloPerformanceTweaks(electronMod);
  setupZaloUpdateBlocker(electronMod, require('child_process'));

  // Add a small delay to ensure Zalo is fully initialized
  setTimeout(() => {
    startCallService();
  }, 2000); // Wait 2 seconds after Zalo starts

  // Clean up on process exit
  process.on('exit', () => {
    stopCallService();
  });

  const { app } = electronMod;

  const monkeypatchWindow = (win) => {
    // Window monkeypatching placeholder if needed in the future
  };

  function setupWindowDevTools(win) {
    if (!win || !win.webContents || win.webContents.__zablindDevToolsSetup) return;
    win.webContents.__zablindDevToolsSetup = true;

    const openDevTools = () => {
      try {
        const loadedUrl = win.webContents.getURL() || "";
        debugLog(`[DEVTOOLS] openDevTools check: url=${loadedUrl}, enableDevTools=${CONFIG.enableDevTools}`);
        if (loadedUrl.startsWith("devtools://") || loadedUrl.startsWith("chrome-devtools://") || loadedUrl.includes("popup-viewer.html") || loadedUrl.includes("shared-worker.html") || loadedUrl.includes("znotification.html")) return;
        if (!win.webContents.isDevToolsOpened()) {
          win.webContents.openDevTools({ mode: 'detach' });
          debugLog(`[DEVTOOLS] Detached DevTools opened for: ${loadedUrl}`);
        }
      } catch (e) {
        debugLog(`[DEVTOOLS] Error opening DevTools: ${e.message}`);
      }
    };

    if (CONFIG.enableDevTools) {
      if (!win.webContents.isLoading() && win.webContents.getURL()) {
        openDevTools();
      }
      win.webContents.on('dom-ready', openDevTools);
      win.webContents.on('did-finish-load', openDevTools);
    }

    try {
      win.webContents.on('before-input-event', (event, input) => {
        if (input.type === 'keyDown') {
          if (input.key === 'F12' || (input.control && input.shift && input.key && input.key.toLowerCase() === 'i')) {
            win.webContents.toggleDevTools();
            debugLog('[DEVTOOLS] Hotkey toggled devtools from before-input-event');
          }
        }
      });
    } catch (e) {}

    try {
      win.webContents.on('context-menu', (e, params) => {
        try {
          if (win.webContents.isDevToolsOpened()) {
            win.webContents.inspectElement(params.x, params.y);
          }
        } catch (err) {}
      });
    } catch (e) {}
  }

  app.on('browser-window-created', (event, win) => {
    setupWindowDevTools(win);
    setupWindowPerformance(win);
    monkeypatchWindow(win);
  });

  // Also patch existing windows if any are already created
  try {
    const { BrowserWindow } = require('electron');
    BrowserWindow.getAllWindows().forEach(win => {
      setupWindowDevTools(win);
      setupWindowPerformance(win);
      monkeypatchWindow(win);
    });
  } catch (e) {}

  // Ensure Call Handler is killed when app quits
  app.on('will-quit', () => {
    stopCallService();
  });

  // Register main process IPC listener for outgoing calls
  try {
    const { ipcMain } = require('electron');
    ipcMain.on('zablind-outgoing-call', (event, callType) => {
      try {
        const { getZablindDir } = require('./utils.js');
        const zablindDir = getZablindDir();
        if (!fs.existsSync(zablindDir)) {
          fs.mkdirSync(zablindDir, { recursive: true });
        }
        const tempFile = path.join(zablindDir, "zablind_outgoing_call_type.json");
        const data = {
          callType: callType,
          timestamp: Date.now(),
          pid: process.pid || 0
        };
        fs.writeFileSync(tempFile, JSON.stringify(data, null, 2), "utf8");
        debugLog(`[IPC] Outgoing call notified: ${callType}`);
      } catch (error) {
        debugLog(`[IPC] Error writing call type in main process: ${error.message}`);
      }
    });
    debugLog('[IPC] Registered zablind-outgoing-call listener in main process');

    const { BrowserWindow } = require('electron');

    ipcMain.on('zablind-activate-browse-mode', (event) => {
      try {
        const win = BrowserWindow.fromWebContents(event.sender);
        if (win) {
          // Momentarily blur and re-focus the window at OS level
          // This triggers WM_ACTIVATE so NVDA automatically creates its Virtual Buffer immediately
          win.blur();
          setTimeout(() => {
            try {
              win.focus();
              win.webContents.focus();
            } catch (e) {}
          }, 40);
        }
      } catch (browseErr) {
        debugLog(`[BROWSE] Error in zablind-activate-browse-mode: ${browseErr.message}`);
      }
    });
    ipcMain.on('zablind-toggle-devtools', (event) => {
      try {
        const win = BrowserWindow.fromWebContents(event.sender);
        if (win && win.webContents) {
          win.webContents.toggleDevTools();
          debugLog('[DEVTOOLS] Toggled devtools via IPC');
        }
      } catch (e) {
        debugLog(`[DEVTOOLS] Error toggling devtools via IPC: ${e.message}`);
      }
    });
    debugLog('[IPC] Registered zablind-toggle-devtools listener in main process');
  } catch (ipcError) {
    debugLog(`[IPC] Error registering ipcMain listener: ${ipcError.message}`);
  }
}



// Export functions for manual control and tests
module.exports = {
  startCallService,
  stopCallService,
  setupZaloUpdateBlocker,
  isBlockedZaloUpdaterCommand,
  isRunning: () => callServiceStarted
};

