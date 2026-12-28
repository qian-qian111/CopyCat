(function(){
  const WV = window.chrome && window.chrome.webview;
  function send(obj){ if (WV) WV.postMessage(obj); }
  function $(id){ return document.getElementById(id); }
  function numOr(v, fb){ const n = parseFloat(v); return Number.isFinite(n) ? n : fb; }

  /* ============================ 主题管理（浅色 / 深色 / 跟随系统） ============================ */
  let themePref = 'system';
  let settingsTheme = 'system';
  const mqDark = window.matchMedia ? window.matchMedia('(prefers-color-scheme: dark)') : null;

  function resolveTheme(pref){
    if (pref === 'light' || pref === 'dark') return pref;
    return (mqDark && mqDark.matches) ? 'dark' : 'light';
  }

  function applyTheme(pref){
    themePref = (pref === 'light' || pref === 'dark') ? pref : 'system';
    const eff = resolveTheme(themePref);
    document.documentElement.setAttribute('data-theme', eff);
    const isDark = eff === 'dark';
    document.querySelectorAll('.theme-toggle').forEach(btn => {
      const sun = btn.querySelector('.icon-sun');
      const moon = btn.querySelector('.icon-moon');
      const label = btn.querySelector('.theme-label');
      if (sun) sun.style.display = isDark ? 'block' : 'none';
      if (moon) moon.style.display = isDark ? 'none' : 'block';
      if (label) label.textContent = isDark ? '浅色' : '深色';
      btn.title = isDark ? '切换到浅色模式' : '切换到深色模式';
    });
  }

  function paintThemeSeg(pref){
    settingsTheme = (pref === 'light' || pref === 'dark') ? pref : 'system';
    document.querySelectorAll('#themeSeg button').forEach(b => {
      b.classList.toggle('active', b.dataset.theme === settingsTheme);
    });
  }

  if (mqDark) {
    const onSysChange = () => { if (themePref === 'system') applyTheme('system'); };
    if (mqDark.addEventListener) mqDark.addEventListener('change', onSysChange);
    else if (mqDark.addListener) mqDark.addListener(onSysChange);
  }
  applyTheme('system');

  document.querySelectorAll('.theme-toggle').forEach(btn => {
    btn.addEventListener('click', () => {
      const next = resolveTheme(themePref) === 'dark' ? 'light' : 'dark';
      applyTheme(next);
      paintThemeSeg(next);
      if (S) S.theme = next;
      send({cmd:'set_theme', theme: next});
    });
  });

  document.querySelectorAll('#themeSeg button').forEach(b => {
    b.addEventListener('click', () => {
      const t = b.dataset.theme;
      paintThemeSeg(t);
      applyTheme(t);
      if (S) S.theme = t;
      send({cmd:'set_theme', theme: t});
    });
  });

  /* ============================ 主页工作台 ============================ */
  let S = null;
  let sel = -1;
  let searchText = '';
  let drawerOpen = false;
  let previewDirty = false;
  let trans = { loading:false, ok:false, text:'', lang:'zh', error:'', forIndex:-1 };
  const MODE_NAME = { local:'本地', hybrid:'混合', ai:'纯 AI' };
  const ENG_NAME = { paddle:'PP-OCR', win:'WinOCR' };

  window.__cc_focus_preview = function(idx){
    setView('home');
    sel = (typeof idx === 'number' ? idx : 0);
    previewDirty = false;
    $('previewBanner').hidden = false;
    renderHome();
    setTimeout(() => {
      const el = $('preview');
      if (el) { el.focus(); el.setSelectionRange(el.value.length, el.value.length); }
    }, 60);
  };

  window.__cc_update = function(st){
    S = st;
    if (st && st.theme) applyTheme(st.theme);
    renderHome();
  };

  function updatePreviewMeta(hist){
    const pmeta = $('previewMeta');
    const curVal = $('preview').value || '';
    const chars = curVal.replace(/\s/g, '').length;
    if (sel >= 0 && hist[sel]) {
      pmeta.textContent = hist[sel].engine_label + ' · ' + hist[sel].time + ' · ' + chars + ' 字';
    } else {
      pmeta.textContent = '';
    }
  }

  function renderHome(){
    if (!S) return;
    document.querySelectorAll('.mode').forEach(el => {
      el.classList.toggle('active', el.dataset.mode === S.mode);
    });
    $('lowq').checked = !!S.hybrid.low_quality;
    const scoreEl = $('score');
    if (document.activeElement !== scoreEl) scoreEl.value = S.hybrid.score;
    $('math').checked = !!S.hybrid.math;
    $('susp').checked = !!S.hybrid.suspicious;
    document.querySelectorAll('.hybrid-only').forEach(el => {
      el.classList.toggle('disabled', S.mode !== 'hybrid');
    });

    const pill = $('pill');
    pill.classList.toggle('paused', !!S.paused);
    const backendTag = {
      'native-ort-v5-server': 'PP-OCRv5(S)',
      'native-ort-v5': 'PP-OCRv5',
      'native-ort-v4': 'PP-OCRv4',
      'native-ort': 'PP-OCR',
      'none': '未就绪',
    };
    const engLabel = S.engine === 'paddle'
      ? (backendTag[S.ocr_backend] || 'PP-OCR')
      : (ENG_NAME[S.engine] || S.engine);

    let txt = S.paused ? '已暂停' : ((S.uia_first ? 'UIA + ' : '') + engLabel);
    if (!S.paused) {
      if (S.portable) txt += ' · 便携';
      if (S.mode !== 'local') txt += S.ai_configured ? ' · AI' : ' · 未配AI';
      if (S.concat_mode) txt += ' · 拼接 ' + (S.concat_len || 0);
    }
    $('pillText').textContent = txt;
    $('footTip').textContent = S.paused
      ? '托盘菜单可恢复'
      : ('取字 ' + (S.hotkey_pick || 'Alt+Q') + ' · 翻译 ' + (S.hotkey_translate || 'Alt+T'));

    const pm = S.post_mode || 'general';
    document.querySelectorAll('#homePostSeg button').forEach(b => b.classList.toggle('active', b.dataset.post === pm));

    // 连取拼接
    $('concatSwitch').checked = !!S.concat_mode;
    $('concatInfo').textContent = S.concat_mode ? ('· 已累计 ' + (S.concat_len || 0) + ' 字') : '';
    $('concatClearBtn').hidden = !(S.concat_mode && (S.concat_len || 0) > 0);
    $('drawerDot').hidden = !S.concat_mode;

    // 历史列表
    const hist = S.history || [];
    if (sel < 0 && hist.length && !searchText.trim()) sel = 0;
    if (sel >= hist.length) sel = hist.length ? hist.length - 1 : -1;
    $('histMeta').textContent = '共 ' + hist.length + ' / ' + S.history_limit + ' 条';
    const list = $('histList');
    list.innerHTML = '';
    const q = searchText.trim().toLowerCase();
    const rows = [];
    hist.forEach((it, i) => {
      if (!q || (it.text || '').toLowerCase().includes(q) || (it.engine_label || '').toLowerCase().includes(q)) {
        rows.push({it: it, i: i});
      }
    });
    if (!rows.length) {
      const d = document.createElement('div');
      d.className = 'empty';
      d.textContent = hist.length ? '没有匹配的历史记录' : '暂无识别记录\n按住 Alt + 右键拖框试试';
      list.appendChild(d);
    } else {
      rows.forEach(r => {
        const it = r.it, i = r.i;
        const row = document.createElement('button');
        row.type = 'button';
        row.className = 'hitem' + (i === sel ? ' active' : '');
        const top = document.createElement('div'); top.className = 'hitem-top';
        const ml = document.createElement('div'); ml.className = 'hitem-meta-l';
        const idx = document.createElement('span'); idx.className = 'hidx'; idx.textContent = '#' + (i + 1);
        const tag = document.createElement('span'); tag.className = 'htag ' + (it.engine || '');
        tag.textContent = it.engine_label || it.engine || '?';
        ml.appendChild(idx); ml.appendChild(tag);
        const time = document.createElement('span'); time.className = 'htime'; time.textContent = it.time || '';
        top.appendChild(ml); top.appendChild(time);
        const text = document.createElement('div'); text.className = 'htext';
        text.textContent = (it.text || '').replace(/\s+/g, ' ');
        row.appendChild(top); row.appendChild(text);
        row.addEventListener('click', () => {
          sel = i; previewDirty = false; $('previewBanner').hidden = true; renderHome();
        });
        list.appendChild(row);
      });
    }

    const prev = $('preview');
    if (sel >= 0 && hist[sel]) {
      if (!previewDirty) prev.value = hist[sel].text || '';
    } else {
      prev.value = '';
    }
    updatePreviewMeta(hist);
    prev.disabled = sel < 0;
    $('copyBtn').disabled = sel < 0;
    $('clearBtn').disabled = hist.length === 0;
    $('transZhBtn').disabled = sel < 0;
    $('transEnBtn').disabled = sel < 0;
    renderTrans();
  }

  function triggerCopy(){
    if (sel < 0) return;
    const val = $('preview').value;
    if (previewDirty) {
      previewDirty = false;
      $('previewBanner').hidden = true;
      send({cmd:'update_history_copy', index: sel, text: val});
    } else {
      $('previewBanner').hidden = true;
      send({cmd:'copy_history', index: sel});
    }
  }

  document.querySelectorAll('.mode').forEach(el => {
    el.addEventListener('click', () => {
      if (!S || S.mode === el.dataset.mode) return;
      S.mode = el.dataset.mode; renderHome();
      send({cmd:'set_mode', mode: el.dataset.mode});
    });
  });

  function sendHybrid(){
    if (!S) return;
    send({
      cmd:'set_hybrid',
      low_quality: $('lowq').checked,
      score: numOr($('score').value, 0.85),
      math: $('math').checked,
      suspicious: $('susp').checked
    });
  }
  ['lowq','math','susp'].forEach(id => $(id).addEventListener('change', sendHybrid));
  $('score').addEventListener('change', sendHybrid);

  $('hybridToggleBtn').addEventListener('click', () => {
    drawerOpen = !drawerOpen;
    $('hybridDrawer').hidden = !drawerOpen;
    $('hybridToggleBtn').classList.toggle('active', drawerOpen);
  });

  $('pickBtn').addEventListener('click', () => send({cmd:'pick'}));
  $('settingsBtn').addEventListener('click', () => send({cmd:'load_settings'}));
  $('copyBtn').addEventListener('click', triggerCopy);
  $('preview').addEventListener('input', () => {
    previewDirty = true;
    if (S) updatePreviewMeta(S.history || []);
  });
  $('preview').addEventListener('keydown', (e) => {
    if ((e.ctrlKey || e.metaKey) && e.key === 'Enter') {
      e.preventDefault();
      triggerCopy();
    }
  });

  document.querySelectorAll('#homePostSeg button').forEach(b => {
    b.addEventListener('click', () => {
      const pm = b.dataset.post;
      if (S) { S.post_mode = pm; renderHome(); }
      send({cmd:'set_post_mode', post_mode: pm});
    });
  });
  $('clearBtn').addEventListener('click', () => {
    sel = -1; previewDirty = false; $('previewBanner').hidden = true; send({cmd:'clear_history'});
  });

  // 连取拼接
  $('concatSwitch').addEventListener('change', () => {
    const on = $('concatSwitch').checked;
    if (S) { S.concat_mode = on; renderHome(); }
    send({cmd:'set_concat', on: on});
  });
  $('concatClearBtn').addEventListener('click', () => send({cmd:'clear_concat'}));

  // 历史搜索 / 导出 / 导入
  $('histSearch').addEventListener('input', () => { searchText = $('histSearch').value; renderHome(); });
  $('exportHistBtn').addEventListener('click', () => send({cmd:'export_history'}));
  $('importHistBtn').addEventListener('click', () => $('importFile').click());
  $('importFile').addEventListener('change', (e) => {
    const f = e.target.files && e.target.files[0];
    if (!f) return;
    const reader = new FileReader();
    reader.onload = () => { send({cmd:'import_history', data: String(reader.result || '')}); };
    reader.onerror = () => { $('histMeta').textContent = '读取文件失败'; };
    reader.readAsText(f, 'utf-8');
    e.target.value = '';
  });
  window.__cc_history_exported = function(res){
    if (res && res.ok) $('histMeta').textContent = '已导出 ' + res.count + ' 条';
    else if (res) $('histMeta').textContent = '导出失败：' + (res.error || '');
  };
  window.__cc_import_result = function(res){
    if (res && res.ok) $('histMeta').textContent = '已导入 ' + res.count + ' 条';
    else if (res) $('histMeta').textContent = '导入失败：' + (res.error || '');
  };

  // 翻译（优先当前预览编辑框内容）
  function doTranslate(lang){
    if (sel < 0 || !S || !S.history || !S.history[sel]) return;
    const curText = $('preview').value;
    trans = { loading:true, ok:false, text:'', lang:lang, error:'', forIndex: sel };
    renderTrans();
    send({cmd:'translate', index: sel, lang: lang, text: curText});
  }
  $('transZhBtn').addEventListener('click', () => doTranslate('zh'));
  $('transEnBtn').addEventListener('click', () => doTranslate('en'));
  $('copyTransBtn').addEventListener('click', () => { if (trans.ok && trans.text) send({cmd:'copy_text', text: trans.text}); });
  window.__cc_translate = function(res){
    if (!res) return;
    trans = {
      loading: false,
      ok: !!res.ok,
      text: res.text || '',
      lang: res.lang || 'zh',
      error: res.error || '',
      forIndex: (res.index !== undefined ? res.index : trans.forIndex),
    };
    if (trans.forIndex === sel) renderTrans();
  };
  function renderTrans(){
    const box = $('transBox');
    if (trans.forIndex !== sel || (!trans.loading && !trans.text && !trans.error)) { box.hidden = true; return; }
    box.hidden = false;
    $('transTitle').textContent = trans.lang === 'en' ? '译文 · English' : '译文 · 简体中文';
    $('transMeta').textContent = trans.loading ? '翻译中…' : '';
    const txtEl = $('transText');
    txtEl.textContent = trans.loading ? '翻译中，请稍候…' : (trans.ok ? trans.text : ('翻译失败：' + trans.error));
    txtEl.className = 'trans-text' + (!trans.loading && !trans.ok ? ' err' : '');
    const canCopy = !trans.loading && trans.ok && !!trans.text;
    $('copyTransBtn').hidden = !canCopy;
    $('copyTransBtn').disabled = !canCopy;
  }

  /* ============================ 视图切换 ============================ */
  let logTimer = null;
  let lastLogText = null;
  function setView(v){
    $('homeView').hidden = v !== 'home';
    $('settingsView').hidden = v !== 'settings';
    $('logView').hidden = v !== 'log';
    if (v !== 'log' && logTimer) { clearInterval(logTimer); logTimer = null; }
  }

  /* ============================ 运行日志 ============================ */
  window.__cc_log = function(p){
    const text = (p && p.text) || '';
    const lines = text.split(/\r?\n/).filter(x => x.length > 0);
    $('logPath').textContent = '日志文件：' + ((p && p.path) || '');
    $('logMeta').textContent = lines.length + ' 行';
    if (text === lastLogText) return;
    lastLogText = text;
    const box = $('logBox');
    box.innerHTML = '';
    if (!lines.length) {
      const d = document.createElement('div'); d.className = 'logline dim'; d.textContent = '（暂无日志）'; box.appendChild(d);
      return;
    }
    lines.forEach(line => {
      const div = document.createElement('div');
      let cls = 'logline';
      if (/error|fail|失败|panic|✕|错误/i.test(line)) cls += ' err';
      else if (/ok|saved|成功|✓|clipboard set|warmup done|re-registered|engine:|installed|uia ok|loaded:/i.test(line)) cls += ' ok';
      else if (/warn|警告/i.test(line)) cls += ' warn';
      div.className = cls;
      div.textContent = line;
      box.appendChild(div);
    });
    box.scrollTop = box.scrollHeight;
  };
  function openLogView(){
    setView('log');
    lastLogText = null;
    send({cmd:'open_log'});
    if (logTimer) clearInterval(logTimer);
    logTimer = setInterval(() => { if (!$('logView').hidden) send({cmd:'get_log'}); }, 1500);
  }
  $('logBtn').addEventListener('click', openLogView);
  $('logRefreshBtn').addEventListener('click', () => { lastLogText = null; send({cmd:'get_log'}); });
  $('logCopyBtn').addEventListener('click', () => send({cmd:'copy_log'}));
  $('logClearBtn').addEventListener('click', () => { lastLogText = null; send({cmd:'clear_log'}); });
  $('logFolderBtn').addEventListener('click', () => send({cmd:'open_log_folder'}));
  $('logBackBtn').addEventListener('click', () => { setView('home'); send({cmd:'refresh'}); });
  $('diagBtn').addEventListener('click', () => { $('diagMsg').textContent = '正在生成诊断包…'; send({cmd:'export_diag'}); });
  window.__cc_diag_result = function(res){
    if (res && res.ok) $('diagMsg').textContent = '诊断包已生成：' + res.path;
    else if (res) $('diagMsg').textContent = '生成失败：' + (res.error || '');
  };

  /* ============================ 设置页 ============================ */
  let PROVIDERS = [];
  let DEFAULTS = null;
  let DEFAULT_OCR_PROMPT = '';
  let DEFAULT_TRANSLATE_PROMPT = '';
  let KEY_SET = false;
  let keyCleared = false;
  let latestReleaseUrl = '';
  let fetching = false;
  let engine = 'paddle';

  function setStatus(text, ok){
    const el = $('aiStatus');
    el.textContent = text;
    el.className = 'status' + (ok === true ? ' ai-ok' : ok === false ? ' ai-error' : '');
  }

  function fillModels(models, pick){
    const dl = $('modelList');
    dl.innerHTML = '';
    (models || []).forEach(m => {
      const o = document.createElement('option');
      o.value = m;
      dl.appendChild(o);
    });
    if (pick) $('ai_model').value = pick;
  }

  function applyProvider(idx, keepModel){
    if (idx < 0 || idx >= PROVIDERS.length) return;
    const p = PROVIDERS[idx];
    if (p.url) $('ai_base_url').value = p.url;
    const cur = keepModel ? $('ai_model').value.trim() : '';
    const models = p.models || [];
    fillModels(models, null);
    if (!cur || models.indexOf(cur) < 0) $('ai_model').value = models[0] || cur;
  }

  function selectProviderByUrl(url){
    let idx = PROVIDERS.length - 1;
    const u = (url || '').toLowerCase();
    for (let i = 0; i < PROVIDERS.length; i++) {
      const pu = (PROVIDERS[i].url || '').toLowerCase();
      if (!pu) continue;
      try {
        const host = new URL(pu).hostname;
        if (u.indexOf(host) >= 0) { idx = i; break; }
      } catch (e) {}
    }
    $('provider').value = String(idx);
    return idx;
  }

  function applyConfig(payload){
    const c = payload.config || {};
    PROVIDERS = payload.providers || [];
    DEFAULTS = payload.defaults || {};
    const selEl = $('provider');
    selEl.innerHTML = '';
    PROVIDERS.forEach((p, i) => {
      const o = document.createElement('option');
      o.value = String(i);
      o.textContent = p.name;
      selEl.appendChild(o);
    });
    $('hotkey_pick').value = c.hotkey_pick || '';
    $('hotkey_toggle').value = c.hotkey_toggle || '';
    $('hotkey_translate').value = c.hotkey_translate || 'Alt+T';
    $('upscale').value = c.upscale;
    $('uia_first').checked = !!c.uia_first;
    $('autostart').checked = !!c.autostart;
    $('save_capture').checked = !!c.save_capture;
    $('preview_before_copy').checked = !!c.preview_before_copy;
    $('post_mode').value = c.post_mode || 'general';
    $('ocr_rec_lang').value = c.ocr_rec_lang || 'auto';
    if ($('krOcrHint')) $('krOcrHint').textContent = payload.korean_ocr_ready ? '（中英日+韩文模型已就绪）' : '（中英日就绪，缺韩文模型）';
    $('overlay_font_size').value = c.overlay_font_size || 'auto';
    $('context_inject').checked = c.context_inject !== false;
    $('glossary_text').value = payload.glossary || '';
    DEFAULT_OCR_PROMPT = payload.default_ocr_prompt || '';
    DEFAULT_TRANSLATE_PROMPT = payload.default_translate_prompt || '';
    $('ocr_prompt').value = payload.ocr_prompt || DEFAULT_OCR_PROMPT;
    $('translate_prompt').value = payload.translate_prompt || DEFAULT_TRANSLATE_PROMPT;
    paintThemeSeg(c.theme || 'system');
    applyTheme(c.theme || 'system');
    $('ai_base_url').value = c.ai_base_url || '';
    KEY_SET = !!c.ai_api_key_set;
    keyCleared = false;
    $('ai_api_key').value = '';
    $('ai_api_key').placeholder = KEY_SET ? '已加密保存（留空保持不变）' : '留空则不启用 AI';
    if ($('clearKeyBtn')) $('clearKeyBtn').hidden = !KEY_SET;
    $('allow_insecure_http').checked = !!c.allow_insecure_http;
    $('auto_check_update').checked = !!c.auto_check_update;
    if ($('appVersionBadge')) $('appVersionBadge').textContent = '当前版本 v' + (payload.app_version || '—');
    latestReleaseUrl = '';
    if ($('checkUpdateBtn')) { $('checkUpdateBtn').disabled = false; $('checkUpdateBtn').textContent = '检查更新'; }
    if ($('openReleaseBtn')) $('openReleaseBtn').textContent = '打开 Releases';
    if ($('updateStatus')) { $('updateStatus').textContent = '点击「检查更新」查看官方 GitHub Releases 是否有新版本。'; $('updateStatus').className = 'status'; }
    if ($('updateNotes')) { $('updateNotes').textContent = ''; $('updateNotes').hidden = true; }
    $('ai_model').value = c.ai_model || '';
    $('translate_model').value = c.translate_model || '';
    $('auto_translate').checked = !!c.auto_translate;
    $('auto_translate_delay_ms').value = c.auto_translate_delay_ms || 900;
    $('ai_fallback_score').value = c.ai_fallback_score;
    $('show_toast').checked = !!c.show_toast;
    $('merge_lines').checked = !!c.merge_lines;
    $('strip_prefix').checked = !!c.strip_prefix;
    $('strip_trailing_count').checked = !!c.strip_trailing_count;
    $('dedupe').checked = !!c.dedupe;
    $('history_limit').value = c.history_limit;
    paintEngine(c.engine);
    const idx = selectProviderByUrl(c.ai_base_url);
    fillModels((PROVIDERS[idx] && PROVIDERS[idx].models) || [], c.ai_model || '');
    $('ai_api_key').type = 'password';
    $('toggleKey').textContent = '显示';
    setStatus('先填好接口地址和 API Key，点「拉取模型」后再「测试连接」。', null);
    $('fetchBtn').disabled = false; $('fetchBtn').textContent = '拉取模型';
    $('testBtn').disabled = false; $('testBtn').textContent = '测试连接';
  }

  window.__cc_settings_open = function(payload){
    applyConfig(payload);
    setView('settings');
  };
  window.__cc_saved = function(){ setView('home'); };

  function paintEngine(eng){
    engine = (eng === 'win' ? 'win' : 'paddle');
    document.querySelectorAll('#engineSeg button').forEach(b => b.classList.toggle('active', b.dataset.engine === engine));
  }
  document.querySelectorAll('#engineSeg button').forEach(b => {
    b.addEventListener('click', () => paintEngine(b.dataset.engine));
  });

  window.__cc_result = function(res){
    if (!res) return;
    if (res.kind === 'models') {
      fetching = false;
      $('fetchBtn').disabled = false;
      $('fetchBtn').textContent = '拉取模型';
      if (res.ok) {
        const cur = $('ai_model').value.trim();
        const list = res.models || [];
        fillModels(list, list.indexOf(cur) >= 0 ? cur : undefined);
        if (list.indexOf(cur) < 0) $('ai_model').value = list[0] || cur;
        setStatus(res.message || '已拉取模型列表', true);
      } else {
        setStatus(res.message || '拉取失败', false);
      }
    } else if (res.kind === 'test') {
      $('testBtn').disabled = false;
      $('testBtn').textContent = '测试连接';
      setStatus(res.message || '', !!res.ok);
    } else if (res.kind === 'update') {
      $('checkUpdateBtn').disabled = false;
      $('checkUpdateBtn').textContent = '检查更新';
      const st = $('updateStatus');
      st.textContent = res.message || '';
      st.className = 'status' + (res.ok ? ' ai-ok' : ' ai-error');
      const notes = $('updateNotes');
      if (res.ok && res.has_update) {
        latestReleaseUrl = res.html_url || '';
        $('openReleaseBtn').textContent = '前往下载 ' + (res.latest_tag || '');
        const detail = (res.published_at ? ('发布日期：' + res.published_at + '\n') : '') + (res.notes_preview || '');
        if (detail.trim()) { notes.textContent = detail.trim(); notes.hidden = false; }
      } else {
        latestReleaseUrl = '';
        $('openReleaseBtn').textContent = '打开 Releases';
        notes.textContent = '';
        notes.hidden = true;
      }
    }
  };

  $('provider').addEventListener('change', () => {
    const idx = parseInt($('provider').value, 10);
    applyProvider(idx, true);
    setStatus('已切换到「' + (PROVIDERS[idx] ? PROVIDERS[idx].name : '') + '」，请确认 API Key 后点「测试连接」。', null);
  });

  $('toggleKey').addEventListener('click', () => {
    const el = $('ai_api_key');
    if (el.type === 'password') { el.type = 'text'; $('toggleKey').textContent = '隐藏'; }
    else { el.type = 'password'; $('toggleKey').textContent = '显示'; }
  });

  if ($('clearKeyBtn')) {
    $('clearKeyBtn').addEventListener('click', () => {
      keyCleared = true;
      $('ai_api_key').value = '';
      $('ai_api_key').placeholder = '点「保存并应用」后将清除已存 Key';
      $('clearKeyBtn').hidden = true;
      setStatus('已标记清除 API Key（点「保存并应用」生效）。', null);
    });
  }
  $('ai_api_key').addEventListener('input', () => {
    if ($('ai_api_key').value.trim().length > 0) keyCleared = false;
  });

  $('fetchBtn').addEventListener('click', () => {
    if (fetching) return;
    const url = $('ai_base_url').value.trim();
    if (!url) { setStatus('请先填写接口地址（或先选服务商）', false); return; }
    fetching = true;
    $('fetchBtn').disabled = true;
    $('fetchBtn').textContent = '拉取中…';
    setStatus('正在拉取模型列表…', null);
    send({
      cmd: 'fetch_models',
      base_url: url,
      api_key: $('ai_api_key').value.trim(),
      allow_insecure_http: $('allow_insecure_http').checked
    });
  });

  $('testBtn').addEventListener('click', () => {
    const url = $('ai_base_url').value.trim();
    const model = $('ai_model').value.trim();
    if (!url) { setStatus('请先填写接口地址', false); return; }
    if (!model) { setStatus('请先选择或输入模型名', false); return; }
    $('testBtn').disabled = true;
    $('testBtn').textContent = '测试中…';
    setStatus('正在测试连接…', null);
    send({
      cmd: 'test_ai',
      base_url: url,
      api_key: $('ai_api_key').value.trim(),
      model: model,
      allow_insecure_http: $('allow_insecure_http').checked
    });
  });

  $('checkUpdateBtn').addEventListener('click', () => {
    $('checkUpdateBtn').disabled = true;
    $('checkUpdateBtn').textContent = '检查中…';
    $('updateStatus').textContent = '正在连接 GitHub Releases…';
    $('updateStatus').className = 'status';
    send({cmd: 'check_update'});
  });
  $('openReleaseBtn').addEventListener('click', () => {
    send({cmd: 'open_release_url', url: latestReleaseUrl});
  });

  $('resetOcrPromptBtn').addEventListener('click', () => {
    $('ocr_prompt').value = DEFAULT_OCR_PROMPT;
    setStatus('已重置 AI 识图提示词为默认版本（点「保存并应用」生效）。', null);
  });
  $('resetTransPromptBtn').addEventListener('click', () => {
    $('translate_prompt').value = DEFAULT_TRANSLATE_PROMPT;
    setStatus('已重置图内翻译提示词为默认版本（点「保存并应用」生效）。', null);
  });

  function collect(){
    return {
      hotkey_pick: $('hotkey_pick').value.trim(),
      hotkey_toggle: $('hotkey_toggle').value.trim(),
      hotkey_translate: $('hotkey_translate').value.trim(),
      engine: engine,
      theme: settingsTheme,
      uia_first: $('uia_first').checked,
      autostart: $('autostart').checked,
      save_capture: $('save_capture').checked,
      preview_before_copy: $('preview_before_copy').checked,
      post_mode: $('post_mode').value,
      ocr_rec_lang: $('ocr_rec_lang').value,
      overlay_font_size: $('overlay_font_size').value,
      context_inject: $('context_inject').checked,
      glossary_text: $('glossary_text').value,
      ocr_prompt: $('ocr_prompt').value,
      translate_prompt: $('translate_prompt').value,
      upscale: numOr($('upscale').value, 0),
      ai_base_url: $('ai_base_url').value.trim(),
      ai_api_key: $('ai_api_key').value.trim(),
      ai_api_key_clear: keyCleared,
      allow_insecure_http: $('allow_insecure_http').checked,
      auto_check_update: $('auto_check_update').checked,
      ai_model: $('ai_model').value.trim(),
      translate_model: $('translate_model').value.trim(),
      auto_translate: $('auto_translate').checked,
      auto_translate_delay_ms: parseInt($('auto_translate_delay_ms').value, 10) || 900,
      ai_fallback_score: numOr($('ai_fallback_score').value, 0.85),
      show_toast: $('show_toast').checked,
      merge_lines: $('merge_lines').checked,
      strip_prefix: $('strip_prefix').checked,
      strip_trailing_count: $('strip_trailing_count').checked,
      dedupe: $('dedupe').checked,
      history_limit: parseInt($('history_limit').value, 10) || 10
    };
  }

  $('saveBtn').addEventListener('click', () => {
    const cfg = collect();
    if (!cfg.hotkey_pick) cfg.hotkey_pick = 'Alt+Q';
    if (!cfg.hotkey_toggle) cfg.hotkey_toggle = 'Alt+W';
    if (!cfg.hotkey_translate) cfg.hotkey_translate = 'Alt+T';
    if (cfg.ai_fallback_score < 0) cfg.ai_fallback_score = 0;
    if (cfg.ai_fallback_score > 1) cfg.ai_fallback_score = 1;
    if (cfg.history_limit < 1) cfg.history_limit = 1;
    if (cfg.history_limit > 50) cfg.history_limit = 50;
    if (cfg.auto_translate_delay_ms < 400) cfg.auto_translate_delay_ms = 400;
    if (cfg.auto_translate_delay_ms > 3000) cfg.auto_translate_delay_ms = 3000;
    setStatus('正在保存…', null);
    send({cmd:'save', cfg: cfg});
  });

  $('cancelBtn').addEventListener('click', () => { setView('home'); send({cmd:'refresh'}); });

  $('defaultsBtn').addEventListener('click', () => {
    if (!DEFAULTS) return;
    $('hotkey_pick').value = DEFAULTS.hotkey_pick;
    $('hotkey_toggle').value = DEFAULTS.hotkey_toggle;
    $('hotkey_translate').value = DEFAULTS.hotkey_translate || 'Alt+T';
    paintEngine(DEFAULTS.engine);
    paintThemeSeg(DEFAULTS.theme || 'system');
    applyTheme(DEFAULTS.theme || 'system');
    $('upscale').value = DEFAULTS.upscale;
    $('uia_first').checked = !!DEFAULTS.uia_first;
    $('autostart').checked = !!DEFAULTS.autostart;
    $('save_capture').checked = !!DEFAULTS.save_capture;
    $('preview_before_copy').checked = !!DEFAULTS.preview_before_copy;
    $('post_mode').value = DEFAULTS.post_mode || 'general';
    $('ocr_rec_lang').value = DEFAULTS.ocr_rec_lang || 'auto';
    $('overlay_font_size').value = DEFAULTS.overlay_font_size || 'auto';
    $('context_inject').checked = DEFAULTS.context_inject !== false;
    $('ocr_prompt').value = DEFAULT_OCR_PROMPT;
    $('translate_prompt').value = DEFAULT_TRANSLATE_PROMPT;
    $('ai_base_url').value = DEFAULTS.ai_base_url;
    $('ai_api_key').value = '';
    $('allow_insecure_http').checked = false;
    $('auto_check_update').checked = false;
    $('ai_model').value = DEFAULTS.ai_model;
    $('translate_model').value = DEFAULTS.translate_model || '';
    $('ai_fallback_score').value = DEFAULTS.ai_fallback_score;
    $('show_toast').checked = !!DEFAULTS.show_toast;
    $('merge_lines').checked = !!DEFAULTS.merge_lines;
    $('strip_prefix').checked = !!DEFAULTS.strip_prefix;
    $('strip_trailing_count').checked = !!DEFAULTS.strip_trailing_count;
    $('dedupe').checked = !!DEFAULTS.dedupe;
    $('history_limit').value = DEFAULTS.history_limit;
    selectProviderByUrl(DEFAULTS.ai_base_url);
    setStatus('已填入默认值（还没保存，点「保存并应用」生效）', null);
  });

  /* ============================ 标题栏拖动与窗口控制 ============================ */
  document.querySelectorAll('.winbtn').forEach(b => {
    b.addEventListener('click', () => send({cmd: b.dataset.act}));
  });
  document.querySelectorAll('.titlebar').forEach(tb => {
    tb.addEventListener('mousedown', e => {
      if (e.button === 0 && !e.target.closest('.winbtn, .theme-toggle')) send({cmd:'drag'});
    });
  });

  send({cmd:'ready'});
})();
