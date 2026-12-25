'use strict';
// Shared setup for the browser suites: a static server for the repository and Chrome.
const fs = require('node:fs'), http = require('node:http'), path = require('node:path');
const { chromium } = require(process.env.ORBIT_PLAYWRIGHT_PATH || 'playwright');
const root = path.resolve(__dirname, '../..');
const types = { '.html': 'text/html', '.js': 'text/javascript', '.css': 'text/css', '.png': 'image/png' };

const createServer = () => http.createServer((request, response) => {
  const file = path.resolve(root, '.' + decodeURIComponent(new URL(request.url, 'http://localhost').pathname));
  if (!file.startsWith(root + path.sep)) { response.writeHead(403).end(); return; }
  try {
    const body = fs.readFileSync(file);
    response.setHeader('Content-Type', types[path.extname(file)] || 'application/octet-stream');
    response.end(body);
  } catch { response.writeHead(404).end(); }
});

const launchBrowser = () => chromium.launch(process.env.ORBIT_BROWSER_EXECUTABLE
  ? { headless: true, executablePath: process.env.ORBIT_BROWSER_EXECUTABLE, args: ['--no-sandbox', '--disable-dev-shm-usage'] }
  : { headless: true, channel: process.env.ORBIT_BROWSER_CHANNEL || 'chrome' });

module.exports = { createServer, launchBrowser };
