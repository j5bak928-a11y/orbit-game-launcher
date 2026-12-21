'use strict';
// Optional browser regression suite: mocked IPC, no real games or remote services.
const assert=require('node:assert/strict');
const fs=require('node:fs');
const path=require('node:path');
const {chromium}=require(process.env.ORBIT_PLAYWRIGHT_PATH||'playwright');
const {installFixture}=require('./fixtures/renderer.cjs');
const root=path.resolve(__dirname,'..');
const settle=page=>page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
(async()=>{
 const browser=await chromium.launch(process.env.ORBIT_BROWSER_EXECUTABLE
  ?{headless:true,executablePath:process.env.ORBIT_BROWSER_EXECUTABLE,args:['--no-sandbox','--disable-dev-shm-usage']}
  :{headless:true,channel:process.env.ORBIT_BROWSER_CHANNEL||'chrome'});
 try{
  const page=await browser.newPage({viewport:{width:1440,height:900}}),errors=[];
  page.on('pageerror',error=>errors.push(error.message));
  const html=fs.readFileSync(path.join(root,'src/ui/index.html'),'utf8')
   .replace(/<meta http-equiv="Content-Security-Policy"[^>]+>/,'')
   .replace(/<script[^>]*src="[^"]+"[^>]*><\/script>/g,'')
   .replace('<link rel="stylesheet" href="./styles.css" />',`<style>${fs.readFileSync(path.join(root,'src/ui/styles.css'),'utf8')}</style>`);
  await page.setContent(html);await page.evaluate(installFixture,{count:5000});
  await page.evaluate(()=>{
   window.experience={launches:0,scans:0};
   window.orbit.launchGame=()=>{window.experience.launches++;return new Promise(resolve=>{window.experience.launchResolve=resolve});};
   window.orbit.discoverGames=()=>{window.experience.scans++;return new Promise(resolve=>{window.experience.scanResolve=resolve});};
  });
  for(const file of ['library-updates.js','app.js'])await page.addScriptTag({content:fs.readFileSync(path.join(root,'src/ui',file),'utf8')});
  await page.locator('.hero').waitFor();assert.match(await page.title(),/Orbit/);
  const lastPoster=page.locator('.home-games .poster-card[data-id="00000000-0000-4000-8000-000000005000"]');
  assert.equal(await lastPoster.count(),0,'Overview keeps far-away rows virtualized');
  await page.locator('#main-scroll').evaluate(el=>{el.scrollTop=el.scrollHeight;});
  await lastPoster.waitFor({state:'attached'});
  await page.locator('#main-scroll').evaluate(el=>{el.scrollTop=0;});
  await settle(page);
  assert.equal(await page.locator('.sidebar .orbit-brand-mark').getAttribute('src'),'../../assets/branding/orbit-generated-mark.png','the existing Orbit logo must remain unchanged');
  assert(await page.locator('.hero [data-action=launch]').evaluate(el=>el.getBoundingClientRect().height>=44),'hero Play control must be comfortably sized');
  await page.locator('.shuffle-btn').click();await page.locator('[role=dialog]').waitFor();
  assert.equal(await page.evaluate(()=>window.experience.launches),0,'suggestions must not launch games');await page.keyboard.press('Escape');
  await page.locator('.hero [data-action=launch]').click();
  assert.equal(await page.locator('.hero [data-action=launch]').getAttribute('aria-busy'),'true');
  assert(await page.locator('.hero [data-action=launch]').isDisabled());
  await page.evaluate(()=>document.querySelector('.hero [data-action=launch]').click());
  assert.equal(await page.evaluate(()=>window.experience.launches),1,'duplicate clicks must not launch twice');
  await page.evaluate(()=>window.experience.launchResolve({message:'Fixture launched'}));
  await page.waitForFunction(()=>!document.querySelector('.hero [data-action=launch]').disabled);
  await page.locator('nav [data-route=library]').click();
  // Exercise long names and missing covers in the real layout before large-library checks.
  await page.evaluate(()=>window.fixture.patch(window.fixture.id(1),{name:'A Remarkably Long Game Title With Several Words And A Final Subtitle'}));
  await page.locator('#global-search').fill('A Remarkably Long Game Title');
  await page.waitForFunction(()=>document.querySelectorAll('.game-card').length===1);
  const label=page.locator('.game-card .game-name');
  assert.equal(await label.evaluate(el=>getComputedStyle(el).textOverflow),'ellipsis','poster caption truncates without stretching the card');
  assert.equal(await label.textContent(),'A Remarkably Long Game Title With Several Words And A Final Subtitle','full title stays available for screen readers');
  assert.equal(await page.locator('.game-card .cover-placeholder-title').count(),1);
  assert.equal(await page.locator('.game-card .cover-source,.game-card .cover-placeholder-note').count(),0,'game covers must not display platform/source labels');
  assert(await page.locator('.game-card .cover-play').evaluate(el=>el.getBoundingClientRect().width>el.closest('.cover').getBoundingClientRect().width*.7),'poster Play button spans most of the artwork');
  assert.equal(await page.locator('.game-card .cover-play').textContent(),'Spelen','poster Play label is visible on reveal');
  await page.locator('.game-card').click();
  assert.equal(await page.locator('[role=dialog] .detail-playtime').count(),1);
  assert.equal(await page.locator('[role=dialog].detail-showcase').count(),1,'game details use the cinematic showcase');
  assert.equal(await page.locator('[role=dialog] .showcase-play').count(),1,'showcase has a dedicated Play action');
  assert.equal(await page.locator('[role=dialog] .showcase-manage [data-action=edit]').count(),1,'Game details exposes management actions');
  await page.keyboard.press('Escape');
  await page.evaluate(()=>window.fixture.patch(window.fixture.id(1),{name:'Game 00000'}));
  await page.locator('#global-search').fill('');
  await page.waitForFunction(()=>document.querySelectorAll('.game-card').length>1);
  assert.equal(await page.locator('#source-filter').count(),0,'platform filters should have one visible control');
  await page.locator('.platform-chip[data-source=epic]').click();
  assert.equal(await page.locator('#game-result-count').textContent(),'2500 games');
  assert.match(await page.locator('#active-filters').textContent(),/Epic Games/);
  await page.locator('#active-filters [data-action=clear-filters]').click();
  assert.equal(await page.locator('#game-result-count').textContent(),'5000 games');
  await page.keyboard.press('Control+k');assert(await page.locator('#global-search').evaluate(node=>node===document.activeElement));
  await page.locator('#global-search').fill('Game 00003');
  await page.waitForFunction(()=>document.querySelectorAll('.game-card').length===1);
  await page.locator('.game-card .card-open-trigger').focus();await page.keyboard.press('Enter');await page.locator('[role=dialog]').waitFor();
  await page.keyboard.press('Tab');assert(await page.locator('[role=dialog]').evaluate(node=>node.contains(document.activeElement)));
  await page.keyboard.press('Escape');assert(await page.locator('.game-card .card-open-trigger').evaluate(node=>node===document.activeElement));
  await page.locator('#global-search').fill('');await settle(page);
  await page.locator('.library-page .page-heading [data-action=scan]').click();
  assert.equal(await page.locator('.library-page .page-heading [data-action=scan]').getAttribute('aria-busy'),'true');
  await page.evaluate(()=>window.experience.scanResolve({games:[],warnings:['Fixture warning'],diagnostics:[
   {provider:'steam',status:'ok',games:5000,warnings:0,durationMs:17},
   {provider:'epic',status:'warning',games:0,warnings:1,durationMs:2},
   {provider:'folder',status:'error',games:0,warnings:1,durationMs:1,path:'/fixture/unavailable'}
  ]}));
  await page.locator('.scan-diagnostics summary').click();
  assert.equal(await page.locator('.diagnostic').count(),3);await page.keyboard.press('Escape');
  assert.equal(await page.locator('.library-page .page-heading [data-action=scan]').getAttribute('aria-busy'),'false');
  const measurements=[];
  for(const width of [1440,1181,1180,910,750,500,390]){
   await page.setViewportSize({width,height:width===910?610:900});
   await page.locator('[data-action=view][data-view=grid]').click();
   for(const fraction of [0,.25,.75,1]){
    await page.evaluate(value=>{const scroll=document.getElementById('main-scroll');scroll.scrollTop=(scroll.scrollHeight-scroll.clientHeight)*value;},fraction);
    await settle(page);
    const result=await page.evaluate(()=>{
     const container=document.querySelector('[data-virtual-items]'),cards=[...container.children],style=getComputedStyle(container);
     const columns=style.gridTemplateColumns.split(' ').length,gap=parseFloat(style.gap);
     const rect=cards[0].getBoundingClientRect(),step=cards[columns]?cards[columns].getBoundingClientRect().top-rect.top:rect.height+gap;
     return{count:cards.length,last:cards.at(-1).dataset.id,step,cardStep:rect.height+gap,
      before:parseFloat(container.previousElementSibling.style.height),overflow:document.documentElement.scrollWidth>innerWidth};
    });
    assert(result.count<=120,'rendered DOM must stay bounded');assert(!result.overflow,'layout must not overflow the window');
    assert(Math.abs(result.step-result.cardStep)<.1,'rows must not drift');
    assert(Math.abs(result.before/result.step-Math.round(result.before/result.step))<.002,'virtual spacer must align to actual rows');
    if(fraction===1)assert.equal(result.last,'00000000-0000-4000-8000-000000005000','the last record must remain reachable');
    measurements.push({width,fraction,...result});
   }
   await page.locator('[data-action=view][data-view=list]').click();
   await page.evaluate(()=>{const scroll=document.getElementById('main-scroll');scroll.scrollTop=scroll.scrollHeight;});await settle(page);
   assert.equal(await page.locator('.game-row').last().getAttribute('data-id'),'00000000-0000-4000-8000-000000005000');
  }
  await page.setViewportSize({width:1440,height:900});await page.locator('nav [data-route=settings]').click();
  await page.locator('#theme-select').selectOption('light');assert.equal(await page.locator('body').getAttribute('data-theme'),'light');
  // Review regressions: cardinality, incremental empty-library transitions,
  // and real delegated image failure handling need separate small fixtures.
  const reviewFailures=[];
  const fixturePage=async count=>{
   const fixture=await browser.newPage({viewport:{width:910,height:610}});
   fixture.on('pageerror',error=>errors.push(error.message));
   await fixture.setContent(html);await fixture.evaluate(installFixture,{count});
   for(const file of ['library-updates.js','app.js'])await fixture.addScriptTag({content:fs.readFileSync(path.join(root,'src/ui',file),'utf8')});
   await fixture.locator('.hero').waitFor();return fixture;
  };
  // The three-dot control opens a lightweight actions menu, not game details.
  {
   const fixture=await fixturePage(12);
   const trigger=fixture.locator('.home-games .game-menu').first();
   await trigger.click();
   const menu=fixture.locator('#game-actions-popup');
   assert.equal(await fixture.locator('[role=dialog]').count(),0,'three dots must not open the full detail dialog');
   assert.equal(await trigger.getAttribute('aria-expanded'),'true');
   assert.equal(await menu.locator('[role=menuitem]').count(),8);
   assert.equal(await menu.locator('[role=menuitemradio]').count(),4);
   assert.equal(await menu.locator('[data-action=edit]').count(),1,'edit remains available in the compact menu');
   assert.equal(await menu.locator('[data-action=remove-confirm]').count(),1,'remove confirmation remains in the compact menu');
   await fixture.keyboard.press('End');
   assert.equal(await fixture.evaluate(()=>document.activeElement.dataset.action),'remove-confirm','keyboard navigation reaches destructive action');
   await fixture.keyboard.press('Escape');
   assert.equal(await menu.count(),0,'Escape closes the dropdown');
   assert(await trigger.evaluate(node=>document.activeElement===node),'Escape returns focus to the trigger');
   await trigger.click();
   await fixture.locator('.home-page .page-heading').click();
   assert.equal(await menu.count(),0,'outside click dismisses the dropdown');
   await trigger.click();
   await menu.locator('[data-action=favorite]').click();
   await fixture.waitForFunction(()=>document.querySelector('.home-games .favorite-float')?.classList.contains('active'));
   assert.equal(await menu.count(),0,'selecting a menu action dismisses it');
   await fixture.locator('.home-games .game-menu').first().click();
   await menu.locator('[data-action=detail]').click();
   assert.equal(await fixture.locator('[role=dialog] .detail-playtime').count(),1,'details remain explicitly available');
   await fixture.keyboard.press('Escape');
   await fixture.locator('.home-games .game-menu').first().click();
   await menu.locator('[data-action=remove-confirm]').click();
   assert.match(await fixture.locator('[role=dialog] h2').textContent(),/Remove from library/,'remove still requires confirmation');
   await fixture.keyboard.press('Escape');
   await fixture.setViewportSize({width:390,height:568});
   await fixture.locator('nav [data-route=library]').click();
   const lastTrigger=fixture.locator('.game-card .game-menu').last();
   await lastTrigger.click();
   const bounds=await menu.boundingBox();
   assert(bounds&&bounds.x>=0&&bounds.y>=0&&bounds.x+bounds.width<=390&&bounds.y+bounds.height<=568,'dropdown stays within a narrow viewport near its bottom edge');
   await fixture.keyboard.press('ArrowDown');
   assert.equal(await fixture.evaluate(()=>document.activeElement.dataset.action),'favorite');
   await fixture.keyboard.press('Tab');
   assert.equal(await menu.count(),0,'Tab dismisses the menu');
   await fixture.locator('.game-card').first().click();
   assert.equal(await fixture.locator('[role=dialog] .detail-playtime').count(),1,'normal card clicks retain details');
   await fixture.close();
  }
  // Image memory: a valid cover must not eagerly load an unused icon behind
  // it. If a cover is broken or wide, its icon must still work as fallback.
  {
   const fixture=await fixturePage(2);
   await fixture.evaluate(()=>{
    const canvas=document.createElement('canvas');canvas.width=10;canvas.height=15;
    const safePng=canvas.toDataURL('image/png');
    window.OrbitArtworkUrl=()=>safePng;
    window.fixture.patch(window.fixture.id(1),{
     cover:'00000000-0000-4000-8000-000000000001.jpg',
     icon:'00000000-0000-4000-8000-000000000002.png',
    });
   });
   await fixture.locator('.home-games .cover-image').first().waitFor();
   assert.equal(await fixture.locator('.home-games .game-card').first().locator('.cover-icon').count(),0,'do not load icons behind valid covers');
   assert.equal(await fixture.locator('.home-games .game-card').first().locator('.cover-image').getAttribute('decoding'),'async');
   assert.equal(await fixture.locator('.hero .hero-portrait .cover-image').getAttribute('fetchpriority'),'high','feature artwork is prioritized');
   await fixture.evaluate(()=>{
    const img=document.querySelector('.home-games .game-card .cover-image');
    Object.defineProperty(img,'naturalWidth',{configurable:true,value:1200});
    Object.defineProperty(img,'naturalHeight',{configurable:true,value:500});
    img.dispatchEvent(new Event('load'));
    img.dispatchEvent(new Event('load')); // repeated image events must not duplicate fallbacks
   });
   assert.equal(await fixture.locator('.home-games .game-card').first().locator('.cover-icon').count(),1,'invalid portrait loads one icon fallback');
   await fixture.locator('nav [data-route=library]').click();
   await fixture.locator('[data-view=list]').click();
   const firstRow=fixture.locator('.game-row').first();
   assert.equal(await firstRow.locator('.list-game-icon').count(),0,'list mode also avoids redundant icon loads');
   await fixture.evaluate(()=>{
    const img=document.querySelector('.game-row .row-cover img:not(.list-game-icon)');
    Object.defineProperty(img,'naturalWidth',{configurable:true,value:1200});
    Object.defineProperty(img,'naturalHeight',{configurable:true,value:500});
    img.dispatchEvent(new Event('load'));
   });
   assert.equal(await firstRow.locator('.list-game-icon').count(),1,'list mode restores icon on wide cover');
   await fixture.evaluate(()=>{
    const img=document.querySelector('.game-row .row-cover img:not(.list-game-icon)');
    img.dispatchEvent(new Event('error'));
    img.dispatchEvent(new Event('error'));
   });
   assert.equal(await firstRow.locator('.list-game-icon').count(),1,'broken covers keep one icon fallback');
   assert(await firstRow.locator('.row-cover img.bad-aspect').count(),'broken covers are hidden');
   await fixture.close();
  }
  for(const playedCount of [1,2,3]){
   const fixture=await fixturePage(3);
   await fixture.evaluate(count=>{for(let index=1;index<=count;index++)window.fixture.patch(window.fixture.id(index),{last_played_at:'2026-10-24T00:00:00.000Z'});},playedCount);
   await settle(fixture);
   const visible=await fixture.locator('.continue-card:visible').count(),expected=Math.min(Math.max(0,playedCount-1),2);
   if(visible!==expected)reviewFailures.push(`910px continuation with ${playedCount} played games: expected ${expected} visible, got ${visible}`);
   await fixture.close();
  }
  // Overview recency: relative dates on one hero meta line, a live label only while
  // the featured game runs, and banner art behind continue cards that have it.
  {
   const fixture=await fixturePage(4);
   await fixture.evaluate(()=>{
    const daysAgo=n=>{const d=new Date();d.setHours(12,0,0,0);d.setDate(d.getDate()-n);return d.toISOString();};
    window.fixture.patch(window.fixture.id(1),{last_played_at:daysAgo(0)});
    window.fixture.patch(window.fixture.id(2),{last_played_at:daysAgo(1),banner:'33333333-3333-4333-8333-333333333333.png'});
    window.fixture.patch(window.fixture.id(3),{last_played_at:daysAgo(3)});
    window.fixture.patch(window.fixture.id(4),{last_played_at:'2019-03-05T12:00:00.000Z'});
   });
   await settle(fixture);
   const hero=fixture.locator('.home-page .hero');
   assert.equal((await hero.locator('.hero-metadata .hero-last-played').textContent()).trim(),'Today','hero shows a relative date on the meta line');
   assert.match(await hero.locator('.hero-last-played').getAttribute('title'),/20\d\d/,'the exact date stays available on hover');
   assert.equal(await hero.locator('.hero-caption').count(),0,'no hero label while the featured game is not running');
   assert.doesNotMatch(await hero.textContent(),/Last played|IN YOUR COLLECTION/i,'the separate last-played line and collection label are gone');
   const cards=fixture.locator('.home-page .continue-card');
   const meta=await cards.locator('.continue-copy span').allTextContents();
   assert.ok(meta.some(text=>text.endsWith('Yesterday')),`a card says Yesterday: ${meta.join(' | ')}`);
   assert.ok(meta.some(text=>text.endsWith('3 days ago')),`a card says 3 days ago: ${meta.join(' | ')}`);
   assert.ok(meta.some(text=>text.endsWith('2019')),`older dates keep their year: ${meta.join(' | ')}`);
   assert.equal(await cards.locator('.continue-backdrop').count(),1,'only the game with banner art gets a backdrop');
   assert.equal(await fixture.locator('.continue-card.has-backdrop .continue-backdrop[aria-hidden=true][alt=""]').count(),1,'the backdrop is decorative');
   await fixture.evaluate(()=>window.fixture.setRunning([window.fixture.id(1)]));
   await settle(fixture);
   assert.equal(await hero.locator('.hero-caption.hero-live').count(),1,'the hero shows Playing now while the featured game runs');
   await fixture.close();
  }
  // Windows High Contrast (forced colors): focus, selection, switches and chart bars
  // must stay visible after the browser replaces author colors with system colors.
  {
   const fixture=await fixturePage(6);
   await fixture.emulateMedia({forcedColors:'active'});
   const probe=await fixture.evaluate(()=>{
    const color=(css,pseudo)=>{const el=document.createElement('span');el.style.cssText=css;document.body.append(el);const value=getComputedStyle(el,pseudo).backgroundColor;el.remove();return value;};
    const highlight=color('background:Highlight'),canvas=color('background:Canvas');
    const make=(cls,tag='div')=>{const el=document.createElement(tag);el.className=cls;el.style.cssText='display:block;width:20px;height:20px';document.body.append(el);return el;};
    const bar=make('statistics-bar has-time'),fill=make('breakdown-fill'),off=make('switch','button'),on=make('switch on','button');
    const result={highlight,canvas,
     bar:getComputedStyle(bar).backgroundColor,fill:getComputedStyle(fill).backgroundColor,
     switchOff:getComputedStyle(off).backgroundColor,switchOn:getComputedStyle(on).backgroundColor,
     knobOff:getComputedStyle(off,'::after').backgroundColor,knobOn:getComputedStyle(on,'::after').backgroundColor,
     activeNav:getComputedStyle(document.querySelector('.sidebar .nav-item.active')).backgroundColor,
     idleNav:getComputedStyle(document.querySelector('.sidebar .nav-item:not(.active)')).backgroundColor};
    for(const el of [bar,fill,off,on])el.remove();
    return result;
   });
   assert.notEqual(probe.highlight,probe.canvas,'forced-colors emulation provides distinct system colors');
   assert.equal(probe.bar,probe.highlight,'statistics bars are painted in Highlight');
   assert.equal(probe.fill,probe.highlight,'breakdown fills are painted in Highlight');
   assert.equal(probe.switchOn,probe.highlight,'an on switch uses Highlight');
   assert.notEqual(probe.switchOff,probe.switchOn,'on and off switches differ');
   assert.notEqual(probe.knobOff,probe.switchOff,'the switch knob is visible against its track');
   assert.equal(probe.activeNav,probe.highlight,'the selected navigation item uses Highlight');
   assert.notEqual(probe.idleNav,probe.activeNav,'selected and unselected navigation items differ');
   await fixture.locator('#global-search').focus();
   const focusRing=await fixture.locator('#global-search').evaluate(el=>{const s=getComputedStyle(el);return {style:s.outlineStyle,width:parseFloat(s.outlineWidth)};});
   assert.equal(focusRing.style,'solid','focused fields show a solid outline in forced colors');
   assert.ok(focusRing.width>=2,`focus outline is at least 2px (got ${focusRing.width})`);
   await fixture.close();
  }
  // Scheduled backups: the switch waits for a folder; schedule, copies and Back up now save.
  {
   const fixture=await fixturePage(3);
   await fixture.locator('nav [data-route=settings]').click();
   const toggle=fixture.locator('[data-action=setting-toggle][data-key=autoBackupEnabled]');
   assert.ok(await toggle.isDisabled(),'automatic backups cannot be turned on before a folder is chosen');
   assert.ok(await fixture.locator('[data-action=backup-now]').isDisabled());
   await fixture.locator('[data-action=choose-backup-folder]').click();
   await fixture.locator('.auto-backup-folder').filter({hasText:'C:/Games'}).waitFor();
   assert.ok(await toggle.isEnabled(),'choosing a folder enables the switch');
   await toggle.click();
   await fixture.waitForFunction(()=>document.querySelector('[data-key=autoBackupEnabled]')?.getAttribute('aria-checked')==='true');
   await fixture.locator('#auto-backup-frequency').selectOption('daily');
   await fixture.locator('#auto-backup-keep').selectOption('10');
   const saved=await fixture.evaluate(async()=>(await window.orbit.saveSettings({})));
   assert.equal(saved.autoBackupEnabled,true);
   assert.equal(saved.autoBackupFolder,'C:/Games');
   assert.equal(saved.autoBackupFrequency,'daily');
   assert.equal(saved.autoBackupKeep,10,'the copies-kept choice is saved as a number');
   assert.match(await fixture.locator('.auto-backup-last').textContent(),/No automatic backup yet/);
   await fixture.locator('[data-action=backup-now]').click();
   await fixture.locator('.auto-backup-last').filter({hasText:'Last backup'}).waitFor();
   assert.match(await fixture.locator('.auto-backup-last').textContent(),/Last backup: Today/,'Back up now updates the last backup line');
   // A scheduled backup runs in the background: its outcome reaches an open Settings page.
   await fixture.evaluate(()=>window.fixture.settingsEvent({autoBackupLastAt:'',autoBackupLastError:'The folder is <b>gone</b>'}));
   await fixture.locator('.auto-backup-error').waitFor();
   assert.match(await fixture.locator('.auto-backup-error').textContent(),/failed: The folder is <b>gone<\/b>/,'a failed scheduled backup is shown, as text');
   await fixture.evaluate(()=>window.fixture.settingsEvent({autoBackupLastAt:new Date().toISOString(),autoBackupLastError:''}));
   assert.match(await fixture.locator('.auto-backup-last').textContent(),/Last backup: Today/,'a finished scheduled backup updates the open page');
   assert.equal(await fixture.locator('.auto-backup-error').count(),0,'a later success clears the failure');
   await fixture.close();
  }
  {
   const fixture=await fixturePage(0),shuffle=fixture.locator('.home-page [data-action=shuffle]');
   assert.equal(await shuffle.count(),0,'an empty library hides the Choose for me suggestion action');
   const id=await fixture.evaluate(async()=>{const result=await window.orbit.addGame({name:'First fixture',source:'manual',executable:'C:/Fixture/Game.exe',tags:[]});return result.game.id;});
   await settle(fixture);
   if(await shuffle.count()!==1||await shuffle.isDisabled())reviewFailures.push('adding the first game must enable hero suggestions without navigation');
   await fixture.evaluate(id=>window.orbit.removeGame(id),id);await settle(fixture);
   if(await shuffle.count()!==0)reviewFailures.push('removing the last game must hide hero suggestions without navigation');
   await fixture.close();
  }
  {
   const fixture=await fixturePage(1);
   await fixture.evaluate(()=>window.fixture.patch(window.fixture.id(1),{icon:'10000000-0000-4000-8000-000000000001.png'}));
   await fixture.locator('nav [data-route=library]').click();
   await fixture.locator('[data-action=view][data-view=list]').click();
   const icon=fixture.locator('.row-cover img.list-game-icon');
   await icon.evaluate(node=>node.dispatchEvent(new Event('error')));
   assert(await icon.evaluate(node=>node.classList.contains('bad-aspect')),'delegated image errors must mark failed icons');
   if(await icon.evaluate(node=>getComputedStyle(node).display)!=='none')reviewFailures.push('failed list icons must hide so the letter fallback remains visible');
   await fixture.close();
  }
  {
   const fixture=await fixturePage(1);
   await fixture.evaluate(()=>{
    window.coverSearch={};
    window.orbit.findOnlineCover=title=>{window.coverSearch.title=title;return new Promise(resolve=>{window.coverSearch.resolve=resolve});};
    window.orbit.chooseArtwork=async()=> '22222222-2222-4222-8222-222222222222.png';
   });
   await fixture.locator('header [data-action=add]').click();
   await fixture.locator('#game-name').fill('My game');
   await fixture.locator('#game-executable').fill('C:/Games/Game.exe');
   await fixture.locator('#cover-search-title').fill('Fortnite');
   await fixture.locator('#cover-search-title').press('Enter');
   assert.equal(await fixture.evaluate(()=>window.coverSearch.title),'Fortnite');
   assert.equal(await fixture.locator('#game-form').count(),1,'Enter must search without saving the editor');
   await fixture.locator('[data-action=choose-art][data-key=cover]').click();
   await fixture.evaluate(()=>window.coverSearch.resolve({cover:'11111111-1111-4111-8111-111111111111.png',message:'Cover found on Epic Games.'}));
   await fixture.waitForFunction(()=>document.querySelector('#cover-search-status')?.textContent.includes('Cover changed while searching; your selection was kept.'));
   assert.equal(await fixture.locator('#game-cover').inputValue(),'22222222-2222-4222-8222-222222222222.png');
   await fixture.locator('[data-action=find-online-art]').click();
   await fixture.evaluate(()=>window.coverSearch.resolve({cover:'11111111-1111-4111-8111-111111111111.png',banner:'33333333-3333-4333-8333-333333333333.png',message:'Cover and banner found on Steam.'}));
   await fixture.waitForFunction(()=>document.querySelector('#cover-search-status')?.textContent.includes('Cover and banner found on Steam.'));
   assert.equal(await fixture.locator('#game-name').inputValue(),'My game');
   assert.equal(await fixture.locator('#game-cover').inputValue(),'11111111-1111-4111-8111-111111111111.png');
   assert.equal(await fixture.locator('#game-banner').inputValue(),'33333333-3333-4333-8333-333333333333.png');
   await fixture.locator('#game-executable').fill('C:/Games/Game.exe');
   await fixture.locator('#game-form [type=submit]').click();
   await fixture.locator('#game-form').waitFor({state:'detached'});
   const game=await fixture.evaluate(async()=>(await window.orbit.listGames()).find(item=>item.name==='My game'));
   assert.equal(game.cover,'11111111-1111-4111-8111-111111111111.png');
   assert.equal(game.banner,'33333333-3333-4333-8333-333333333333.png');
   assert.equal(game.name,'My game');
   assert(!Object.hasOwn(game,'cover-search-title'));
   await fixture.close();
  }
  // Process-watch rules: the editor validates and saves the tracked process names.
  {
   const fixture=await fixturePage(1);
   await fixture.locator('header [data-action=add]').click();
   await fixture.locator('#game-name').fill('Launcher Wrapped');
   await fixture.locator('#game-executable').fill('C:/Games/Wrapped/Launcher.exe');
   await fixture.locator('#game-form summary').filter({hasText:'Advanced launch options'}).click();
   assert.equal(await fixture.locator('#game-watch').getAttribute('aria-describedby'),'game-watch-help','the help text describes the field');
   await fixture.locator('#game-watch').fill('C:\\Games\\Wrapped\\Game.exe');
   await fixture.locator('#game-form [type=submit]').click();
   assert.equal(await fixture.locator('#game-form').count(),1,'an invalid process name keeps the editor open');
   assert.equal(await fixture.locator('#game-watch').getAttribute('aria-invalid'),'true','a full path is rejected');
   await fixture.locator('#game-watch').fill(' Game.exe, GameHelper.exe ,, ');
   await fixture.locator('#game-form [type=submit]').click();
   await fixture.locator('#game-form').waitFor({state:'detached'});
   const saved=await fixture.evaluate(async()=>(await window.orbit.listGames()).find(item=>item.name==='Launcher Wrapped'));
   assert.deepEqual(saved.watch_processes,['Game.exe','GameHelper.exe'],'names are trimmed and empty entries dropped');
   await fixture.locator('.game-card').filter({hasText:'Launcher Wrapped'}).first().locator('.game-menu').click();
   await fixture.locator('#game-actions-popup [data-action=edit]').click();
   await fixture.locator('#game-form').waitFor();
   assert.ok(await fixture.locator('#game-watch').isVisible(),'Advanced launch options open when a game has tracked processes');
   assert.equal(await fixture.locator('#game-watch').inputValue(),'Game.exe, GameHelper.exe','saved rules show when editing again');
   await fixture.close();
  }
  // v0.6.0: personal notes & ratings (editor, details, search/sort), Library Health Check, and SteamGridDB key setting.
  {
   const fixture=await fixturePage(4);
   await fixture.evaluate(()=>{
    window.healthChecks=0;
    window.orbit.checkLibraryHealth=async()=>{
     window.healthChecks++;
     const all=await window.orbit.listGames();
     const target=all[0];
     return {
      checked:all.length,healthy:all.length-1,
      summary:{missingExecutable:1,missingInstallPath:0,brokenCover:0,missingCover:1},
      issues:[{id:target.id,name:target.name,source:target.source,play_status:target.play_status,hidden:target.hidden,executable:'C:/Missing/Game.exe',install_path:'C:/Missing',cover:'',problems:['missing_executable','missing_cover']}],
      truncated:false
     };
    };
   });
   // Rate & add notes from Game Details showcase
   await fixture.locator('.home-games .game-card').first().click();
   await fixture.locator('.detail-showcase .showcase-personal').waitFor();
   await fixture.locator('.detail-showcase [data-action="set-rating"][data-rating="5"]').click();
   await fixture.waitForFunction(()=>document.querySelector('.detail-showcase .rating-value-label')?.textContent.includes('5 / 5'));
   await fixture.locator('.detail-showcase [data-action="edit-note"]').click();
   await fixture.locator('#detail-notes-input').fill('Custom Ultra HD texture pack installed');
   await fixture.locator('#detail-notes-form [type=submit]').click();
   await fixture.locator('.showcase-notes-text').waitFor();
   assert.match(await fixture.locator('.showcase-notes-text').textContent(),/Ultra HD texture pack/);
   await fixture.keyboard.press('Escape');
   // Search by notes text & rating: operator and sort by Highest rated
   await fixture.locator('nav [data-route=library]').click();
   await fixture.locator('#global-search').fill('texture pack');
   await fixture.waitForFunction(()=>document.querySelectorAll('.game-card').length===1);
   await fixture.locator('#global-search').fill('rating:>=4');
   await fixture.waitForFunction(()=>document.querySelectorAll('.game-card').length===1);
   await fixture.locator('#global-search').fill('');
   await fixture.waitForFunction(()=>document.querySelectorAll('.game-card').length===4);
   await fixture.locator('#sort-by').selectOption('rating');
   await settle(fixture);
   assert.equal(await fixture.locator('.game-card').first().getAttribute('data-id'),await fixture.evaluate(()=>window.fixture.id(1)));
   await fixture.locator('[data-action=view][data-view=list]').click();
   assert.equal(await fixture.locator('.game-row').first().locator('.row-rating').count(),1,'list row displays rating badge for rated games');
   // Settings: SteamGridDB key & Library Health Check modal
   await fixture.locator('nav [data-route=settings]').click();
   await fixture.locator('#sgdb-api-key').fill('sgdb_fixture_token');
   await fixture.locator('[data-action="save-sgdb-key"]').click();
   await fixture.waitForFunction(()=>document.querySelector('[data-action="clear-sgdb-key"]')!==null);
   await fixture.locator('[data-action="health-check"]').click();
   await fixture.locator('.health-summary').waitFor();
   assert.equal(await fixture.evaluate(()=>window.healthChecks),1);
   assert.equal(await fixture.locator('.health-issue-row').count(),1);
   assert.equal(await fixture.locator('[data-action="health-relocate"]').count(),1);
   assert.equal(await fixture.locator('[data-action="health-find-cover"]').count(),1);
   await fixture.locator('[data-action="health-complete"]').click();
   await fixture.waitForFunction(()=>window.healthChecks===2);
   await fixture.keyboard.press('Escape');
   await fixture.close();
  }
  assert.deepEqual(reviewFailures,[],'interface review regressions');
  assert.deepEqual(errors,[]);
  const report={browser:browser.version(),libraryGames:5000,gridPositions:measurements.length,listBottoms:7,errors,measurements};
  if(process.env.ORBIT_QA_OUTPUT){fs.mkdirSync(process.env.ORBIT_QA_OUTPUT,{recursive:true});fs.writeFileSync(path.join(process.env.ORBIT_QA_OUTPUT,'experience.json'),JSON.stringify(report,null,2)+'\n');}
  console.log(`Experience checks passed: 5,000 games, ${measurements.length} grid positions, 7 list bottoms; filters, launch/scan feedback, keyboard and theme.`);
 }finally{await browser.close();}
})().catch(error=>{console.error(error);process.exitCode=1;});
