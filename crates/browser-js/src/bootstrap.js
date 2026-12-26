(function (__native, __userAgent) {
  'use strict';

  const windowObj = globalThis;
  const WINDOW_TARGET = -2;
  const nodeCache = new Map();
  const listeners = new Map();

  function asString(value) {
    return value === null || value === undefined ? '' : String(value);
  }

  function attrOrNull(value) {
    return value === undefined || value === null ? null : String(value);
  }

  function defineHidden(obj, key, value, writable) {
    Object.defineProperty(obj, key, {
      value: value,
      writable: !!writable,
      enumerable: false,
      configurable: true,
    });
  }

  function nodeIdOf(obj) {
    const id = obj === null || obj === undefined ? undefined : obj.__nodeId;
    if (typeof id !== 'number' || id < 0) {
      throw new TypeError('Illegal invocation: not a Node');
    }
    return id;
  }

  function unwrapNode(value) {
    if (value === null || value === undefined) {
      throw new TypeError('The provided value is not a Node');
    }
    const id = value.__nodeId;
    if (typeof id !== 'number' || id < 0) {
      throw new TypeError('The provided value is not a Node');
    }
    return id;
  }

  function wrapNode(id) {
    if (typeof id !== 'number' || id < 0) return null;
    const key = Math.floor(id);
    let node = nodeCache.get(key);
    if (node === undefined) {
      node = Object.create(NODE_PROTO);
      defineHidden(node, '__nodeId', key, false);
      nodeCache.set(key, node);
    }
    return node;
  }

  function purgeSubtree(rootId) {
    const stack = __native.childNodes(rootId).slice();
    let guard = 0;
    while (stack.length > 0 && guard++ < 200000) {
      const id = stack.pop();
      listeners.delete(id);
      nodeCache.delete(id);
      const kids = __native.childNodes(id);
      for (let i = 0; i < kids.length; i++) stack.push(kids[i]);
    }
  }

  // -------------------------------------------------------------------
  // classList
  // -------------------------------------------------------------------

  function readClasses(id) {
    const raw = __native.getClassList(id);
    if (raw === undefined || raw === null) return [];
    const out = [];
    const parts = String(raw).split(/\s+/);
    for (let i = 0; i < parts.length; i++) {
      if (parts[i]) out.push(parts[i]);
    }
    return out;
  }

  function writeClasses(id, list) {
    const seen = new Set();
    const out = [];
    for (let i = 0; i < list.length; i++) {
      const token = String(list[i]);
      if (token && !seen.has(token)) {
        seen.add(token);
        out.push(token);
      }
    }
    __native.setClassList(id, out.join(' '));
  }

  function makeClassList(id) {
    const list = {
      add(...tokens) {
        const cur = readClasses(id);
        for (let i = 0; i < tokens.length; i++) {
          const t = String(tokens[i]);
          if (t && cur.indexOf(t) < 0) cur.push(t);
        }
        writeClasses(id, cur);
      },
      remove(...tokens) {
        const drop = tokens.map(String);
        const cur = readClasses(id).filter(function (t) { return drop.indexOf(t) < 0; });
        writeClasses(id, cur);
      },
      contains(token) {
        return readClasses(id).indexOf(String(token)) >= 0;
      },
      toggle(token, force) {
        const t = String(token);
        const cur = readClasses(id);
        const idx = cur.indexOf(t);
        if (force === undefined) {
          if (idx >= 0) {
            cur.splice(idx, 1);
            writeClasses(id, cur);
            return false;
          }
          cur.push(t);
          writeClasses(id, cur);
          return true;
        }
        if (force) {
          if (idx < 0) {
            cur.push(t);
            writeClasses(id, cur);
          }
          return true;
        }
        if (idx >= 0) {
          cur.splice(idx, 1);
          writeClasses(id, cur);
        }
        return false;
      },
      replace(oldToken, newToken) {
        const cur = readClasses(id);
        const idx = cur.indexOf(String(oldToken));
        if (idx < 0) return false;
        cur[idx] = String(newToken);
        writeClasses(id, cur);
        return true;
      },
      item(index) {
        const cur = readClasses(id);
        return index >= 0 && index < cur.length ? cur[index] : null;
      },
      get length() {
        return readClasses(id).length;
      },
      get value() {
        return readClasses(id).join(' ');
      },
      toString() {
        return readClasses(id).join(' ');
      },
      forEach(cb, thisArg) {
        const cur = readClasses(id);
        for (let i = 0; i < cur.length; i++) cb.call(thisArg, cur[i], i, list);
      },
      [Symbol.iterator]() {
        return readClasses(id)[Symbol.iterator]();
      },
    };
    return list;
  }

  // -------------------------------------------------------------------
  // style / dataset
  // -------------------------------------------------------------------

  function kebabCase(prop) {
    if (prop.indexOf('--') === 0) return prop;
    return prop.replace(/[A-Z]/g, function (m) { return '-' + m.toLowerCase(); });
  }

  function makeStyle(id) {
    const base = {
      getPropertyValue(name) {
        return attrOrNull(__native.getStyle(id, String(name))) || '';
      },
      setProperty(name, value) {
        __native.setStyle(id, String(name), asString(value));
      },
      removeProperty(name) {
        const key = String(name);
        const old = base.getPropertyValue(key);
        __native.setStyle(id, key, '');
        return old;
      },
      get cssText() {
        return attrOrNull(__native.getAttribute(id, 'style')) || '';
      },
      set cssText(value) {
        __native.setAttribute(id, 'style', asString(value));
      },
    };
    return new Proxy(base, {
      get(target, prop) {
        if (prop === 'cssText') return target.cssText;
        if (typeof prop !== 'string') return target[prop];
        if (prop in target) return target[prop];
        return target.getPropertyValue(kebabCase(prop));
      },
      set(target, prop, value) {
        if (prop === 'cssText') {
          target.cssText = value;
          return true;
        }
        if (typeof prop === 'string') {
          target.setProperty(kebabCase(prop), value);
          return true;
        }
        return false;
      },
      deleteProperty(target, prop) {
        if (typeof prop === 'string') target.setProperty(kebabCase(prop), '');
        return true;
      },
      has(target, prop) {
        if (typeof prop !== 'string') return prop in target;
        return prop === 'cssText' || (prop in target) || target.getPropertyValue(kebabCase(prop)) !== '';
      },
    });
  }

  function dataAttr(name) {
    return 'data-' + String(name).replace(/[A-Z]/g, function (m) { return '-' + m.toLowerCase(); });
  }

  function makeDataset(id) {
    return new Proxy({}, {
      get(target, prop) {
        if (typeof prop !== 'string') return undefined;
        const value = attrOrNull(__native.getAttribute(id, dataAttr(prop)));
        return value === null ? undefined : value;
      },
      set(target, prop, value) {
        if (typeof prop !== 'string') return true;
        __native.setAttribute(id, dataAttr(prop), asString(value));
        return true;
      },
      deleteProperty(target, prop) {
        if (typeof prop === 'string') __native.removeAttribute(id, dataAttr(prop));
        return true;
      },
      has(target, prop) {
        if (typeof prop !== 'string') return false;
        return !!__native.hasAttribute(id, dataAttr(prop));
      },
    });
  }

  // -------------------------------------------------------------------
  // Minimal selector matching for node-scoped querySelector(All)
  // -------------------------------------------------------------------

  function parseSelectorCompound(text) {
    const out = { tag: '', id: '', classes: [], attrs: [] };
    let i = 0;
    while (i < text.length) {
      const ch = text[i];
      if (ch === '*') { i++; continue; }
      if (ch === '.' || ch === '#') {
        let j = i + 1;
        while (j < text.length && '.#[:'.indexOf(text[j]) < 0) j++;
        const value = text.slice(i + 1, j);
        if (ch === '.') out.classes.push(value); else out.id = value;
        i = j;
      } else if (ch === '[') {
        let j = text.indexOf(']', i);
        if (j < 0) j = text.length;
        const inner = text.slice(i + 1, j).trim();
        const eq = inner.indexOf('=');
        if (eq >= 0) {
          out.attrs.push([inner.slice(0, eq).trim(), inner.slice(eq + 1).trim().replace(/^["']|["']$/g, '')]);
        } else {
          out.attrs.push([inner, null]);
        }
        i = j + 1;
      } else {
        let j = i;
        while (j < text.length && '.#[:'.indexOf(text[j]) < 0) j++;
        if (j === i) { i++; continue; }
        out.tag = text.slice(i, j).toLowerCase();
        i = j;
      }
    }
    return out;
  }

  function parseSelector(selector) {
    const groups = [];
    let group = '', depth = 0;
    for (let i = 0; i < selector.length; i++) {
      const ch = selector[i];
      if (ch === '[' || ch === '(') depth++;
      else if (ch === ']' || ch === ')') depth = Math.max(0, depth - 1);
      if (ch === ',' && depth === 0) { groups.push(group); group = ''; }
      else group += ch;
    }
    if (group.trim()) groups.push(group);
    return groups.map(function (text) {
      const seq = [];
      let cur = '', comb = null;
      const push = function () {
        if (cur.trim()) {
          seq.push({ comp: parseSelectorCompound(cur.trim()), comb: comb });
          cur = '';
          comb = null;
        }
      };
      for (let i = 0; i < text.length; i++) {
        const ch = text[i];
        if (ch === '>' || ch === '+' || ch === '~') { push(); comb = ch; }
        else if (ch === ' ' || ch === '\t' || ch === '\n') {
          if (cur.trim()) { push(); if (!comb) comb = ' '; }
        } else cur += ch;
      }
      push();
      return seq;
    }).filter(function (seq) { return seq.length > 0; });
  }

  function matchSelectorCompound(id, comp) {
    const tag = __native.tagName(id);
    if (tag === undefined || tag === null) return false;
    if (comp.tag && String(tag).toLowerCase() !== comp.tag) return false;
    if (comp.id !== '') {
      const v = __native.getAttribute(id, 'id');
      if (v === undefined || v === null || String(v) !== comp.id) return false;
    }
    if (comp.classes.length > 0) {
      const raw = __native.getClassList(id);
      const classes = raw === undefined || raw === null ? [] : String(raw).split(/\s+/);
      for (let i = 0; i < comp.classes.length; i++) {
        if (classes.indexOf(comp.classes[i]) < 0) return false;
      }
    }
    for (let i = 0; i < comp.attrs.length; i++) {
      const v = __native.getAttribute(id, comp.attrs[i][0]);
      if (v === undefined || v === null) return false;
      if (comp.attrs[i][1] !== null && String(v) !== comp.attrs[i][1]) return false;
    }
    return true;
  }

  function matchSelector(id, seq, index) {
    if (!matchSelectorCompound(id, seq[index].comp)) return false;
    if (index === 0) return true;
    const comb = seq[index].comb;
    if (comb === '>') {
      const p = __native.parentNode(id);
      return p >= 0 && __native.isElement(p) && matchSelector(p, seq, index - 1);
    }
    if (comb === '+') {
      let s = __native.previousSibling(id), guard = 0;
      while (s >= 0 && guard++ < 200000) {
        if (__native.isElement(s)) return matchSelector(s, seq, index - 1);
        s = __native.previousSibling(s);
      }
      return false;
    }
    if (comb === '~') {
      let s = __native.previousSibling(id), guard = 0;
      while (s >= 0 && guard++ < 200000) {
        if (__native.isElement(s) && matchSelector(s, seq, index - 1)) return true;
        s = __native.previousSibling(s);
      }
      return false;
    }
    let p = __native.parentNode(id), guard = 0;
    while (p >= 0 && guard++ < 200000) {
      if (__native.isElement(p) && matchSelector(p, seq, index - 1)) return true;
      p = __native.parentNode(p);
    }
    return false;
  }

  // -------------------------------------------------------------------
  // Node wrappers
  // -------------------------------------------------------------------

  const NODE_PROTO = {
    get nodeType() {
      const id = nodeIdOf(this);
      return __native.isElement(id) ? 1 : 3;
    },
    get tagName() {
      const id = nodeIdOf(this);
      const t = __native.tagName(id);
      return t === undefined || t === null ? null : String(t).toUpperCase();
    },
    get nodeName() {
      return this.tagName === null ? '#text' : this.tagName;
    },
    get localName() {
      const id = nodeIdOf(this);
      const t = __native.tagName(id);
      return t === undefined || t === null ? null : String(t);
    },
    get id() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.getAttribute(id, 'id')) || '';
    },
    set id(value) {
      const id = nodeIdOf(this);
      __native.setAttribute(id, 'id', asString(value));
    },
    get className() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.getClassList(id)) || '';
    },
    set className(value) {
      const id = nodeIdOf(this);
      __native.setClassList(id, asString(value));
    },
    get classList() {
      const id = nodeIdOf(this);
      if (!this.__classList) defineHidden(this, '__classList', makeClassList(id), true);
      return this.__classList;
    },
    get style() {
      const id = nodeIdOf(this);
      if (!this.__style) defineHidden(this, '__style', makeStyle(id), true);
      return this.__style;
    },
    get dataset() {
      const id = nodeIdOf(this);
      if (!this.__dataset) defineHidden(this, '__dataset', makeDataset(id), true);
      return this.__dataset;
    },
    get textContent() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.textContent(id));
    },
    get innerText() {
      return this.textContent || '';
    },
    set textContent(value) {
      const id = nodeIdOf(this);
      __native.setTextContent(id, asString(value));
    },
    get innerHTML() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.innerHTML(id));
    },
    set innerHTML(value) {
      const id = nodeIdOf(this);
      purgeSubtree(id);
      __native.setInnerHTML(id, asString(value));
    },
    get parentNode() {
      const id = nodeIdOf(this);
      return wrapNode(__native.parentNode(id));
    },
    get parentElement() {
      const id = nodeIdOf(this);
      const p = __native.parentNode(id);
      if (p < 0) return null;
      return __native.isElement(p) ? wrapNode(p) : null;
    },
    get childNodes() {
      const id = nodeIdOf(this);
      return __native.childNodes(id).map(wrapNode);
    },
    get children() {
      const id = nodeIdOf(this);
      return __native.childNodes(id).filter(function (k) { return __native.isElement(k); }).map(wrapNode);
    },
    get firstChild() {
      const id = nodeIdOf(this);
      const kids = __native.childNodes(id);
      return kids.length > 0 ? wrapNode(kids[0]) : null;
    },
    get lastChild() {
      const id = nodeIdOf(this);
      const kids = __native.childNodes(id);
      return kids.length > 0 ? wrapNode(kids[kids.length - 1]) : null;
    },
    get firstElementChild() {
      const id = nodeIdOf(this);
      const kids = __native.childNodes(id);
      for (let i = 0; i < kids.length; i++) {
        if (__native.isElement(kids[i])) return wrapNode(kids[i]);
      }
      return null;
    },
    get lastElementChild() {
      const id = nodeIdOf(this);
      const kids = __native.childNodes(id);
      for (let i = kids.length - 1; i >= 0; i--) {
        if (__native.isElement(kids[i])) return wrapNode(kids[i]);
      }
      return null;
    },
    get nextSibling() {
      const id = nodeIdOf(this);
      return wrapNode(__native.nextSibling(id));
    },
    get previousSibling() {
      const id = nodeIdOf(this);
      return wrapNode(__native.previousSibling(id));
    },
    get nextElementSibling() {
      const id = nodeIdOf(this);
      let cur = __native.nextSibling(id);
      let guard = 0;
      while (cur >= 0 && guard++ < 200000) {
        if (__native.isElement(cur)) return wrapNode(cur);
        cur = __native.nextSibling(cur);
      }
      return null;
    },
    get previousElementSibling() {
      const id = nodeIdOf(this);
      let cur = __native.previousSibling(id);
      let guard = 0;
      while (cur >= 0 && guard++ < 200000) {
        if (__native.isElement(cur)) return wrapNode(cur);
        cur = __native.previousSibling(cur);
      }
      return null;
    },
    get value() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.getValue(id)) || '';
    },
    set value(value) {
      const id = nodeIdOf(this);
      __native.setValue(id, asString(value));
    },
    get checked() {
      const id = nodeIdOf(this);
      return !!__native.getChecked(id);
    },
    set checked(value) {
      const id = nodeIdOf(this);
      __native.setChecked(id, !!value);
    },
    appendChild(child) {
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      return __native.appendChild(id, childId) ? child : null;
    },
    insertBefore(child, reference) {
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      const refId = reference === undefined || reference === null ? undefined : unwrapNode(reference);
      return __native.insertBefore(id, childId, refId) ? child : null;
    },
    removeChild(child) {
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      return __native.removeChild(id, childId) ? child : null;
    },
    remove() {
      const id = nodeIdOf(this);
      __native.removeNode(id);
    },
    cloneNode(deep) {
      const id = nodeIdOf(this);
      const tag = __native.tagName(id);
      if (tag === undefined || tag === null) {
        return documentObj.createTextNode(this.textContent || '');
      }
      const clone = documentObj.createElement(String(tag));
      const cloneId = nodeIdOf(clone);
      const names = __native.getAttributeNames(id);
      for (let i = 0; i < names.length; i++) {
        const name = String(names[i]);
        const value = __native.getAttribute(id, name);
        if (value !== undefined && value !== null) {
          __native.setAttribute(cloneId, name, String(value));
        }
      }
      if (deep) {
        const html = __native.innerHTML(id);
        if (html !== undefined && html !== null && String(html) !== '') {
          __native.setInnerHTML(cloneId, String(html));
        }
      }
      return clone;
    },
    querySelector(selector) {
      if (selector === undefined || selector === null) return null;
      const all = this.querySelectorAll(selector);
      return all.length > 0 ? all[0] : null;
    },
    querySelectorAll(selector) {
      if (selector === undefined || selector === null) return [];
      const id = nodeIdOf(this);
      const groups = parseSelector(String(selector));
      if (groups.length === 0) return [];
      const out = [];
      const stack = __native.childNodes(id).slice().reverse();
      let guard = 0;
      while (stack.length > 0 && guard++ < 200000) {
        const cur = stack.pop();
        if (__native.isElement(cur)) {
          for (let g = 0; g < groups.length; g++) {
            const seq = groups[g];
            if (matchSelector(cur, seq, seq.length - 1)) {
              out.push(wrapNode(cur));
              break;
            }
          }
          const kids = __native.childNodes(cur);
          for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
        }
      }
      return out;
    },
    getElementsByTagName(tag) {
      const id = nodeIdOf(this), want = String(tag).trim().toLowerCase();
      const all = __native.querySelectorAll(want || '*'), out = [];
      for (let i = 0; i < all.length; i++) {
        let p = __native.parentNode(all[i]), g = 0;
        while (p >= 0 && g++ < 200000) {
          if (p === id) { out.push(wrapNode(all[i])); break; }
          p = __native.parentNode(p);
        }
      }
      return out;
    },
    getAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return null;
      return attrOrNull(__native.getAttribute(id, String(name)));
    },
    setAttribute(name, value) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return;
      __native.setAttribute(id, String(name), String(value));
    },
    removeAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return;
      __native.removeAttribute(id, String(name));
    },
    hasAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return false;
      return !!__native.hasAttribute(id, String(name));
    },
    addEventListener(type, callback, options) {
      addListener(nodeIdOf(this), String(type), callback, options);
    },
    removeEventListener(type, callback, options) {
      removeListener(nodeIdOf(this), String(type), callback, options);
    },
    click() {
      const id = nodeIdOf(this);
      dispatchInternal(id, 'click', true, true, {
        mouse: { x: 0, y: 0, button: 0, shiftKey: false, ctrlKey: false, altKey: false, metaKey: false },
      });
    },
    toString() {
      const id = nodeIdOf(this);
      const t = __native.tagName(id);
      if (t === undefined || t === null) return this.textContent || '';
      return '[object ' + String(t).toUpperCase() + 'Element]';
    },
  };

  // -------------------------------------------------------------------
  // Listeners and event dispatch
  // -------------------------------------------------------------------

  function normalizeOptions(options) {
    if (typeof options === 'boolean') return { capture: options, once: false };
    if (options && typeof options === 'object') {
      return { capture: !!options.capture, once: !!options.once };
    }
    return { capture: false, once: false };
  }

  function bucket(targetId, type, capture, create) {
    let byTarget = listeners.get(targetId);
    if (!byTarget) {
      if (!create) return null;
      byTarget = new Map();
      listeners.set(targetId, byTarget);
    }
    let byType = byTarget.get(type);
    if (!byType) {
      if (!create) return null;
      byType = { capture: [], bubble: [] };
      byTarget.set(type, byType);
    }
    return capture ? byType.capture : byType.bubble;
  }

  function addListener(targetId, type, callback, options) {
    if (callback === null || callback === undefined) return;
    const isFn = typeof callback === 'function';
    const isObj = typeof callback === 'object' && typeof callback.handleEvent === 'function';
    if (!isFn && !isObj) return;
    const opt = normalizeOptions(options);
    const list = bucket(targetId, type, opt.capture, true);
    for (let i = 0; i < list.length; i++) {
      if (list[i].callback === callback) return;
    }
    list.push({ callback: callback, once: opt.once });
  }

  function removeListener(targetId, type, callback, options) {
    const opt = normalizeOptions(options);
    const list = bucket(targetId, type, opt.capture, false);
    if (!list) return;
    for (let i = 0; i < list.length; i++) {
      if (list[i].callback === callback) {
        list.splice(i, 1);
        return;
      }
    }
  }

  function removeEntry(targetId, type, capture, entry) {
    const list = bucket(targetId, type, capture, false);
    if (!list) return;
    const idx = list.indexOf(entry);
    if (idx >= 0) list.splice(idx, 1);
  }

  function eventPath(targetId) {
    const path = [];
    let cur = targetId;
    let guard = 0;
    while (cur >= 0 && guard++ < 200000) {
      path.push(cur);
      const parent = __native.eventParent(cur);
      if (parent < 0 || parent === cur) break;
      cur = parent;
    }
    const doc = __native.documentNode();
    const last = path[path.length - 1];
    if (doc >= 0 && last !== doc && __native.parentNode(last) === doc) {
      path.push(doc);
    }
    return path;
  }

  function applyModifiers(event, mod) {
    if (!mod) return;
    event.shiftKey = !!mod.shiftKey;
    event.ctrlKey = !!mod.ctrlKey;
    event.altKey = !!mod.altKey;
    event.metaKey = !!mod.metaKey;
  }

  function dispatchInternal(targetId, type, bubbles, cancelable, detail) {
    const eventType = String(type);
    const event = {
      type: eventType,
      target: null,
      currentTarget: null,
      bubbles: !!bubbles,
      cancelable: !!cancelable,
      defaultPrevented: false,
      isTrusted: false,
      timeStamp: Date.now(),
      _stopped: false,
      _immediateStopped: false,
      preventDefault: function () {
        if (this.cancelable) this.defaultPrevented = true;
      },
      stopPropagation: function () {
        this._stopped = true;
      },
      stopImmediatePropagation: function () {
        this._stopped = true;
        this._immediateStopped = true;
      },
    };
    applyModifiers(event, detail);
    if (detail && detail.mouse) {
      const m = detail.mouse;
      event.clientX = m.x;
      event.clientY = m.y;
      event.pageX = m.x;
      event.pageY = m.y;
      event.x = m.x;
      event.y = m.y;
      event.button = m.button;
      event.buttons = 0;
      applyModifiers(event, m);
    }
    if (detail && detail.key) {
      const k = detail.key;
      event.key = k.key;
      event.code = k.code;
      event.repeat = false;
      applyModifiers(event, k);
    }

    const docId = __native.documentNode();
    const wrapTarget = function (id) {
      if (id === WINDOW_TARGET) return windowObj;
      if (id === docId) return documentObj;
      return wrapNode(id);
    };
    const path = eventPath(targetId);
    event.target = wrapTarget(targetId);
    const connected = path.indexOf(docId) >= 0 || targetId === docId;

    const invokeAt = function (bucketTarget, capture) {
      if (event._immediateStopped) return;
      const list = bucket(bucketTarget, eventType, capture, false);
      if (!list || list.length === 0) return;
      event.currentTarget = wrapTarget(bucketTarget);
      const snapshot = list.slice();
      for (let i = 0; i < snapshot.length; i++) {
        if (event._immediateStopped) break;
        const entry = snapshot[i];
        if (entry.once) removeEntry(bucketTarget, eventType, capture, entry);
        if (typeof entry.callback === 'function') {
          entry.callback.call(event.currentTarget, event);
        } else {
          entry.callback.handleEvent(event);
        }
      }
    };

    if (connected && !event._immediateStopped) {
      invokeAt(WINDOW_TARGET, true);
    }
    if (!event._stopped) {
      for (let i = path.length - 1; i >= 1; i--) {
        invokeAt(path[i], true);
        if (event._stopped) break;
      }
    }
    if (!event._stopped) {
      invokeAt(path[0], true);
      if (!event._immediateStopped) invokeAt(path[0], false);
    }
    if (!event._stopped && event.bubbles) {
      for (let i = 1; i < path.length; i++) {
        invokeAt(path[i], false);
        if (event._stopped) break;
      }
      if (!event._stopped && connected) invokeAt(WINDOW_TARGET, false);
    }
    event.currentTarget = null;
    return !!event.defaultPrevented;
  }

  // -------------------------------------------------------------------
  // document / window objects
  // -------------------------------------------------------------------

  const documentObj = {
    getElementById(id) {
      if (id === undefined || id === null) return null;
      const found = __native.getElementById(String(id));
      return found >= 0 ? wrapNode(found) : null;
    },
    querySelector(selector) {
      if (selector === undefined || selector === null) return null;
      const found = __native.querySelector(String(selector));
      return found >= 0 ? wrapNode(found) : null;
    },
    querySelectorAll(selector) {
      if (selector === undefined || selector === null) return [];
      return __native.querySelectorAll(String(selector)).map(wrapNode);
    },
    getElementsByClassName(cls) {
      if (cls === undefined || cls === null) return [];
      return __native.getElementsByClassName(String(cls)).map(wrapNode);
    },
    getElementsByTagName(tag) {
      if (tag === undefined || tag === null) return [];
      return __native.getElementsByTagName(String(tag)).map(wrapNode);
    },
    createElement(tag) {
      return wrapNode(__native.createElement(String(tag)));
    },
    createTextNode(text) {
      return wrapNode(__native.createTextNode(asString(text)));
    },
    get body() {
      const found = __native.querySelector('body');
      return found >= 0 ? wrapNode(found) : null;
    },
    get head() {
      const found = __native.querySelector('head');
      return found >= 0 ? wrapNode(found) : null;
    },
    get documentElement() {
      let found = __native.querySelector('html');
      if (found < 0) {
        const doc = __native.documentNode();
        const kids = __native.childNodes(doc);
        for (let i = 0; i < kids.length; i++) {
          if (__native.isElement(kids[i])) {
            found = kids[i];
            break;
          }
        }
      }
      return found >= 0 ? wrapNode(found) : null;
    },
    get title() {
      const found = __native.querySelector('title');
      if (found >= 0) return attrOrNull(__native.textContent(found)) || '';
      return '';
    },
    set title(value) {
      __native.setDocumentTitle(asString(value));
    },
    get activeElement() {
      const found = __native.activeElement();
      return found >= 0 ? wrapNode(found) : null;
    },
    get location() {
      return locationObj;
    },
    get URL() {
      return __native.currentUrl();
    },
    addEventListener(type, callback, options) {
      addListener(__native.documentNode(), String(type), callback, options);
    },
    removeEventListener(type, callback, options) {
      removeListener(__native.documentNode(), String(type), callback, options);
    },
  };

  // -------------------------------------------------------------------
  // location / history / storage
  // -------------------------------------------------------------------

  function parseHref(href) {
    const s = String(href);
    const m = /^([A-Za-z][A-Za-z0-9+.-]*:)\/\/([^\/?#]*)([^?#]*)(\?[^#]*)?(#.*)?$/.exec(s);
    if (m) {
      const authority = m[2] || '';
      const pm = /:(\d+)$/.exec(authority);
      const port = pm ? pm[1] : '';
      const hostname = authority.replace(/^[^@]*@/, '').replace(/:\d+$/, '');
      return {
        protocol: m[1],
        host: authority,
        hostname: hostname,
        port: port,
        pathname: m[3] || '/',
        search: m[4] || '',
        hash: m[5] || '',
        origin: m[1] + '//' + authority,
      };
    }
    const fm = /^([A-Za-z][A-Za-z0-9+.-]*:)(.*)$/.exec(s);
    if (fm) {
      let rest = fm[2];
      let hash = '';
      let search = '';
      const hi = rest.indexOf('#');
      if (hi >= 0) {
        hash = rest.slice(hi);
        rest = rest.slice(0, hi);
      }
      const qi = rest.indexOf('?');
      if (qi >= 0) {
        search = rest.slice(qi);
        rest = rest.slice(0, qi);
      }
      return {
        protocol: fm[1],
        host: '',
        hostname: '',
        port: '',
        pathname: rest || '',
        search: search,
        hash: hash,
        origin: 'null',
      };
    }
    return { protocol: '', host: '', hostname: '', port: '', pathname: s, search: '', hash: '', origin: 'null' };
  }

  const locationObj = {
    get href() {
      return __native.currentUrl();
    },
    set href(value) {
      __native.navigate(String(value));
    },
    get protocol() {
      return parseHref(__native.currentUrl()).protocol;
    },
    get host() {
      return parseHref(__native.currentUrl()).host;
    },
    get hostname() {
      return parseHref(__native.currentUrl()).hostname;
    },
    get port() {
      return parseHref(__native.currentUrl()).port;
    },
    get pathname() {
      return parseHref(__native.currentUrl()).pathname;
    },
    get search() {
      return parseHref(__native.currentUrl()).search;
    },
    get hash() {
      return parseHref(__native.currentUrl()).hash;
    },
    get origin() {
      return parseHref(__native.currentUrl()).origin;
    },
    assign(url) {
      __native.navigate(String(url));
    },
    replace(url) {
      __native.navigate(String(url));
    },
    reload() {
      __native.navigate(__native.currentUrl());
    },
    toString() {
      return __native.currentUrl();
    },
  };

  let historyState = null;

  function historyArgs(state) {
    let json;
    try {
      json = JSON.stringify(state === undefined ? null : state);
    } catch (_e) {
      json = 'null';
    }
    if (json === undefined) json = 'null';
    return json;
  }

  const historyObj = {
    get state() {
      return historyState;
    },
    get length() {
      return 1;
    },
    pushState(state, _title, url) {
      const ok = __native.pushState(
        historyArgs(state),
        url === undefined || url === null ? undefined : String(url)
      );
      if (ok) historyState = state === undefined ? null : state;
    },
    replaceState(state, _title, url) {
      const ok = __native.replaceState(
        historyArgs(state),
        url === undefined || url === null ? undefined : String(url)
      );
      if (ok) historyState = state === undefined ? null : state;
    },
    back() {
      __native.historyBack();
    },
    forward() {
      __native.historyForward();
    },
    go(delta) {
      const d = Number(delta) || 0;
      if (d < 0) {
        for (let i = 0; i < -d; i++) __native.historyBack();
      } else if (d > 0) {
        for (let i = 0; i < d; i++) __native.historyForward();
      }
    },
  };

  function createStorage(backend) {
    const api = {
      getItem(key) {
        const v = backend.get(String(key));
        return v === undefined ? null : v;
      },
      setItem(key, value) {
        backend.set(String(key), asString(value));
      },
      removeItem(key) {
        backend.remove(String(key));
      },
      clear() {
        backend.clear();
      },
    };
    return new Proxy(api, {
      get(target, prop) {
        if (typeof prop !== 'string') return target[prop];
        if (prop in target) return target[prop];
        const v = backend.get(prop);
        return v === undefined ? undefined : v;
      },
      set(target, prop, value) {
        if (typeof prop !== 'string') return false;
        if (prop in target) {
          target[prop] = value;
          return true;
        }
        backend.set(prop, asString(value));
        return true;
      },
      deleteProperty(target, prop) {
        if (typeof prop !== 'string') return true;
        if (prop in target) return false;
        backend.remove(prop);
        return true;
      },
      has(target, prop) {
        if (typeof prop !== 'string') return prop in target;
        return (prop in target) || backend.get(prop) !== undefined;
      },
    });
  }

  const nativeStorageBackend = {
    get(key) {
      const value = attrOrNull(__native.storageGet(key));
      return value === null ? undefined : value;
    },
    set(key, value) {
      __native.storageSet(key, value);
    },
    remove(key) {
      __native.storageRemove(key);
    },
    clear() {
      __native.storageClear();
    },
  };

  const memoryStorage = new Map();
  const sessionBackend = {
    get(key) {
      return memoryStorage.has(key) ? memoryStorage.get(key) : undefined;
    },
    set(key, value) {
      memoryStorage.set(key, value);
    },
    remove(key) {
      memoryStorage.delete(key);
    },
    clear() {
      memoryStorage.clear();
    },
  };

  const localStorageObj = createStorage(nativeStorageBackend);
  const sessionStorageObj = createStorage(sessionBackend);

  // -------------------------------------------------------------------
  // console
  // -------------------------------------------------------------------

  function formatArg(value) {
    if (typeof value === 'string') return value;
    if (typeof value === 'undefined') return 'undefined';
    if (value === null) return 'null';
    if (typeof value === 'object' || typeof value === 'function') {
      try {
        const s = JSON.stringify(value);
        if (s !== undefined) return s;
      } catch (_e) {
        // fall through to String()
      }
    }
    try {
      return String(value);
    } catch (_e) {
      return '[object]';
    }
  }

  function consoleWrite(level, args) {
    const parts = [];
    for (let i = 0; i < args.length; i++) parts.push(formatArg(args[i]));
    __native.consoleLog(level, parts.join(' '));
  }

  const consoleObj = {
    log(...args) { consoleWrite('log', args); },
    info(...args) { consoleWrite('info', args); },
    debug(...args) { consoleWrite('debug', args); },
    warn(...args) { consoleWrite('warn', args); },
    error(...args) { consoleWrite('error', args); },
  };

  // -------------------------------------------------------------------
  // timers
  // -------------------------------------------------------------------

  let lastNow = 0;
  let nextTimerId = 1;
  const timers = new Map();

  function normalizeDelay(delay) {
    let d = Number(delay);
    if (!isFinite(d) || d < 0) d = 0;
    return d;
  }

  function scheduleTimer(kind, callback, delay, args) {
    const id = nextTimerId++;
    let fn = callback;
    if (typeof callback === 'string') {
      const source = callback;
      fn = function () { return (0, eval)(source); };
    }
    if (typeof fn !== 'function') return id;
    let d = normalizeDelay(delay);
    let interval = 0;
    let passTime = false;
    if (kind === 'interval') {
      if (d < 1) d = 1;
      interval = d;
    } else if (kind === 'raf') {
      if (d <= 0) d = 16;
      passTime = true;
    }
    timers.set(id, {
      kind: kind,
      callback: fn,
      args: args || [],
      due: lastNow + d,
      interval: interval,
      passTime: passTime,
    });
    return id;
  }

  function setTimeoutFn(callback, delay, ...args) {
    return scheduleTimer('timeout', callback, delay, args);
  }

  function setIntervalFn(callback, delay, ...args) {
    return scheduleTimer('interval', callback, delay, args);
  }

  function requestAnimationFrameFn(callback) {
    return scheduleTimer('raf', callback, 16, []);
  }

  function clearTimerFn(id) {
    timers.delete(Number(id));
  }

  function queueMicrotaskFn(callback) {
    if (typeof callback !== 'function') throw new TypeError('queueMicrotask requires a function');
    Promise.resolve().then(callback);
  }

  function runTimersInternal(nowValue) {
    const now = Number(nowValue);
    lastNow = now;
    let budget = 10000;
    for (;;) {
      let nextId = -1;
      let nextTimer = null;
      for (const entry of timers) {
        const id = entry[0];
        const t = entry[1];
        if (t.due <= now) {
          if (nextTimer === null || t.due < nextTimer.due || (t.due === nextTimer.due && id < nextId)) {
            nextTimer = t;
            nextId = id;
          }
        }
      }
      if (nextTimer === null) break;
      if (budget-- <= 0) throw new Error('timer execution budget exceeded');
      if (nextTimer.kind === 'interval') {
        nextTimer.due = now + Math.max(1, nextTimer.interval);
      } else {
        timers.delete(nextId);
      }
      if (nextTimer.passTime) {
        nextTimer.callback.call(null, now);
      } else {
        nextTimer.callback.apply(null, nextTimer.args);
      }
    }
  }

  // -------------------------------------------------------------------
  // fetch
  // -------------------------------------------------------------------

  function fetchFn(input, options) {
    const url = String(input);
    const opts = options && typeof options === 'object' ? options : {};
    const method = String(opts.method || 'GET').toUpperCase();
    let body;
    if (opts.body !== undefined && opts.body !== null) body = String(opts.body);
    let contentType;
    const headers = opts.headers;
    if (headers !== undefined && headers !== null) {
      if (typeof headers.get === 'function') {
        const v = headers.get('content-type');
        if (v !== undefined && v !== null) contentType = String(v);
      } else if (Array.isArray(headers)) {
        for (let i = 0; i < headers.length; i++) {
          const pair = headers[i];
          if (pair && String(pair[0]).toLowerCase() === 'content-type') contentType = String(pair[1]);
        }
      } else if (typeof headers === 'object') {
        const keys = Object.keys(headers);
        for (let i = 0; i < keys.length; i++) {
          if (keys[i].toLowerCase() === 'content-type') contentType = String(headers[keys[i]]);
        }
      }
    }
    const raw = __native.fetch(url, method, body, contentType);
    if (raw[0] === 'error') {
      const message = raw[5] === undefined || raw[5] === null || raw[5] === '' ? 'fetch failed' : String(raw[5]);
      return Promise.reject(new TypeError(message));
    }
    const status = Number(raw[2]);
    const respUrl = String(raw[3]);
    const respType = raw[4] === undefined || raw[4] === null || raw[4] === '' ? null : String(raw[4]);
    const bodyText = raw[5] === undefined || raw[5] === null ? '' : String(raw[5]);
    const response = {
      ok: raw[1] === '1',
      status: status,
      statusText: '',
      url: respUrl,
      type: 'basic',
      headers: {
        get(name) {
          return String(name).toLowerCase() === 'content-type' ? respType : null;
        },
        has(name) {
          return String(name).toLowerCase() === 'content-type' && respType !== null;
        },
      },
      text() {
        return Promise.resolve(bodyText);
      },
      json() {
        try {
          return Promise.resolve(JSON.parse(bodyText));
        } catch (e) {
          return Promise.reject(e);
        }
      },
    };
    return Promise.resolve(response);
  }

  // -------------------------------------------------------------------
  // window / global installation
  // -------------------------------------------------------------------

  const navigatorObj = { userAgent: __userAgent || '' };

  function windowAddEventListener(type, callback, options) {
    addListener(WINDOW_TARGET, String(type), callback, options);
  }

  function windowRemoveEventListener(type, callback, options) {
    removeListener(WINDOW_TARGET, String(type), callback, options);
  }

  windowObj.window = windowObj;
  windowObj.self = windowObj;
  windowObj.top = windowObj;
  windowObj.document = documentObj;
  windowObj.console = consoleObj;
  Object.defineProperty(windowObj, 'location', {
    get: function () { return locationObj; },
    set: function (value) { __native.navigate(String(value)); },
    enumerable: true,
    configurable: true,
  });
  windowObj.history = historyObj;
  windowObj.localStorage = localStorageObj;
  windowObj.sessionStorage = sessionStorageObj;
  windowObj.navigator = navigatorObj;
  windowObj.fetch = fetchFn;
  windowObj.setTimeout = setTimeoutFn;
  windowObj.clearTimeout = clearTimerFn;
  windowObj.setInterval = setIntervalFn;
  windowObj.clearInterval = clearTimerFn;
  windowObj.requestAnimationFrame = requestAnimationFrameFn;
  windowObj.cancelAnimationFrame = clearTimerFn;
  windowObj.queueMicrotask = queueMicrotaskFn;
  windowObj.addEventListener = windowAddEventListener;
  windowObj.removeEventListener = windowRemoveEventListener;
  windowObj.__browser_dispatch = dispatchInternal;
  windowObj.__browser_run_timers = runTimersInternal;
})(globalThis.__browser_native, globalThis.__browser_user_agent);
