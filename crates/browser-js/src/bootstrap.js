(function (__native, __userAgent, __platform, __hardwareConcurrency) {
  'use strict';

  const windowObj = globalThis;
  const WINDOW_TARGET = -2;
  const DOCUMENT_TARGET = __native.documentNode();
  const nodeCache = new Map();
  const listeners = new Map();
  const fragmentOf = new Map();
  const mutationObservers = [];
  let mutationFlushScheduled = false;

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
    if (key === DOCUMENT_TARGET) return documentObj;
    let node = nodeCache.get(key);
    if (node === undefined) {
      let proto = NODE_PROTO;
      if (__native.isElement(key)) {
        const ns = __native.namespaceURI(key);
        if (ns && ns !== 'http://www.w3.org/1999/xhtml') {
          if (ns === 'http://www.w3.org/2000/svg') {
            const tag = __native.tagName(key);
            const lower = tag === null || tag === undefined ? '' : String(tag).toLowerCase();
            proto = lower === 'svg'
              ? SVGSVGElement.prototype
              : (SVG_TAG_PROTOTYPES[lower] || SVGElement.prototype);
          } else if (ns === 'http://www.w3.org/1998/Math/MathML') {
            proto = MathMLElement.prototype;
          } else {
            proto = Element.prototype;
          }
        } else {
          const tag = __native.tagName(key);
          const lower = tag === null || tag === undefined ? '' : String(tag).toLowerCase();
          proto = HTML_TAG_PROTOTYPES[lower] || HTMLElement.prototype;
        }
      } else {
        proto = Text.prototype;
      }
      node = Object.create(proto);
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
      const cached = nodeCache.get(id);
      if (cached) fragmentOf.delete(cached);
      nodeCache.delete(id);
      const kids = __native.childNodes(id);
      for (let i = 0; i < kids.length; i++) stack.push(kids[i]);
    }
  }

  function isConnectedId(id) {
    let cur = id;
    let guard = 0;
    while (cur >= 0 && guard++ < 200000) {
      if (cur === DOCUMENT_TARGET) return true;
      cur = __native.parentNode(cur);
    }
    return false;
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
    const old = __native.getClassList(id);
    const next = out.join(' ');
    __native.setClassList(id, next);
    const oldText = old === undefined || old === null ? '' : String(old);
    if (oldText !== next) notifyAttributeMutation(id, 'class', old === undefined ? null : old);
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

  function makeComputedStyle(id) {
    const base = {
      getPropertyValue(name) {
        if (name === undefined || name === null) return '';
        const value = __native.computedStyle(id, String(name));
        return value === undefined || value === null ? '' : String(value);
      },
      getPropertyPriority(_name) {
        return '';
      },
      item(_index) {
        return '';
      },
    };
    return new Proxy(base, {
      get(target, prop) {
        if (typeof prop !== 'string') return target[prop];
        if (prop in target) return target[prop];
        if (prop === 'cssText') return '';
        return target.getPropertyValue(kebabCase(prop));
      },
      set() {
        return true;
      },
      has(target, prop) {
        if (typeof prop !== 'string') return prop in target;
        return prop === 'cssText' || (prop in target) || target.getPropertyValue(kebabCase(prop)) !== '';
      },
    });
  }

  function getComputedStyleFn(element, _pseudoElement) {
    if (!element || typeof element !== 'object' || typeof element.__nodeId !== 'number' ||
        element.__nodeId < 0 || element.nodeType !== 1) {
      throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
    }
    return makeComputedStyle(element.__nodeId);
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

  function selectorMatches(id, selector) {
    const groups = parseSelector(String(selector));
    for (let g = 0; g < groups.length; g++) {
      const seq = groups[g];
      if (matchSelector(id, seq, seq.length - 1)) return true;
    }
    return false;
  }

  function querySelectorAllFromIds(rootIds, selector) {
    if (selector === undefined || selector === null) return [];
    const groups = parseSelector(String(selector));
    if (groups.length === 0) return [];
    const out = [];
    const stack = [];
    for (let i = rootIds.length - 1; i >= 0; i--) stack.push(rootIds[i]);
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
  }

  // -------------------------------------------------------------------
  // Event classes, EventTarget and dispatch
  // -------------------------------------------------------------------

  function nowMono() {
    try {
      const v = Number(__native.performanceNow());
      return isFinite(v) ? v : 0;
    } catch (_e) {
      return 0;
    }
  }

  class DOMException extends Error {
    constructor(message, name) {
      super(message === undefined ? '' : String(message));
      this.name = name === undefined ? 'Error' : String(name);
    }
    get code() {
      return DOM_EXCEPTION_CODES[this.name] || 0;
    }
  }
  const DOM_EXCEPTION_CODES = {
    IndexSizeError: 1,
    HierarchyRequestError: 3,
    WrongDocumentError: 4,
    InvalidCharacterError: 5,
    NoModificationAllowedError: 7,
    NotFoundError: 8,
    NotSupportedError: 9,
    InUseAttributeError: 10,
    InvalidStateError: 11,
    SyntaxError: 12,
    InvalidModificationError: 13,
    NamespaceError: 14,
    InvalidAccessError: 15,
    TypeMismatchError: 17,
    SecurityError: 18,
    NetworkError: 19,
    AbortError: 20,
    URLMismatchError: 21,
    QuotaExceededError: 22,
    TimeoutError: 23,
    InvalidNodeTypeError: 24,
    DataCloneError: 25,
  };

  class Event {
    constructor(type, init) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to construct 'Event': 1 argument required, but only 0 present.");
      }
      const opts = init && typeof init === 'object' ? init : {};
      this.type = String(type);
      this.bubbles = !!opts.bubbles;
      this.cancelable = !!opts.cancelable;
      this.composed = !!opts.composed;
      this.defaultPrevented = false;
      this.isTrusted = false;
      this.timeStamp = nowMono();
      this.target = null;
      this.srcElement = null;
      this.currentTarget = null;
      this.eventPhase = 0;
      this._stopped = false;
      this._immediateStopped = false;
      this._dispatching = false;
      this._passive = false;
      this._path = [];
    }
    get returnValue() {
      return !this.defaultPrevented;
    }
    set returnValue(value) {
      if (value === false) this.preventDefault();
    }
    get cancelBubble() {
      return !!this._stopped;
    }
    set cancelBubble(value) {
      if (value) this._stopped = true;
    }
    preventDefault() {
      if (this.cancelable && !this._passive) this.defaultPrevented = true;
    }
    stopPropagation() {
      this._stopped = true;
    }
    stopImmediatePropagation() {
      this._stopped = true;
      this._immediateStopped = true;
    }
    composedPath() {
      return this._path ? this._path.slice() : [];
    }
    initEvent(type, bubbles, cancelable) {
      this.type = String(type);
      this.bubbles = !!bubbles;
      this.cancelable = !!cancelable;
      this.defaultPrevented = false;
      this._stopped = false;
      this._immediateStopped = false;
    }
  }
  Event.NONE = 0;
  Event.CAPTURING_PHASE = 1;
  Event.AT_TARGET = 2;
  Event.BUBBLING_PHASE = 3;

  class CustomEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.detail = opts.detail === undefined ? null : opts.detail;
    }
    initCustomEvent(type, bubbles, cancelable, detail) {
      this.initEvent(type, bubbles, cancelable);
      this.detail = detail === undefined ? null : detail;
    }
  }

  class UIEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.view = opts.view === undefined ? null : opts.view;
      this.detail = opts.detail === undefined ? 0 : Number(opts.detail) || 0;
      this.which = opts.which === undefined ? 0 : Number(opts.which) || 0;
    }
    initUIEvent(type, bubbles, cancelable, view, detail) {
      this.initEvent(type, bubbles, cancelable);
      this.view = view === undefined ? null : view;
      this.detail = detail === undefined ? 0 : Number(detail) || 0;
    }
  }

  class MouseEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      const clientX = opts.clientX === undefined ? 0 : Number(opts.clientX) || 0;
      const clientY = opts.clientY === undefined ? 0 : Number(opts.clientY) || 0;
      this.screenX = opts.screenX === undefined ? clientX : Number(opts.screenX) || 0;
      this.screenY = opts.screenY === undefined ? clientY : Number(opts.screenY) || 0;
      this.clientX = clientX;
      this.clientY = clientY;
      this.pageX = opts.pageX === undefined ? clientX : Number(opts.pageX) || 0;
      this.pageY = opts.pageY === undefined ? clientY : Number(opts.pageY) || 0;
      this.x = clientX;
      this.y = clientY;
      this.offsetX = clientX;
      this.offsetY = clientY;
      this.movementX = opts.movementX === undefined ? 0 : Number(opts.movementX) || 0;
      this.movementY = opts.movementY === undefined ? 0 : Number(opts.movementY) || 0;
      this.button = opts.button === undefined ? 0 : Number(opts.button) || 0;
      this.buttons = opts.buttons === undefined ? 0 : Number(opts.buttons) || 0;
      this.relatedTarget = opts.relatedTarget === undefined ? null : opts.relatedTarget;
      this.ctrlKey = !!opts.ctrlKey;
      this.shiftKey = !!opts.shiftKey;
      this.altKey = !!opts.altKey;
      this.metaKey = !!opts.metaKey;
    }
    getModifierState(key) {
      switch (String(key)) {
        case 'Control': return this.ctrlKey;
        case 'Shift': return this.shiftKey;
        case 'Alt': return this.altKey;
        case 'Meta': return this.metaKey;
        default: return false;
      }
    }
    initMouseEvent(type, bubbles, cancelable, view, detail, screenX, screenY,
                   clientX, clientY, ctrlKey, altKey, shiftKey, metaKey, button, relatedTarget) {
      this.initUIEvent(type, bubbles, cancelable, view, detail);
      this.screenX = Number(screenX) || 0;
      this.screenY = Number(screenY) || 0;
      this.clientX = Number(clientX) || 0;
      this.clientY = Number(clientY) || 0;
      this.pageX = this.clientX;
      this.pageY = this.clientY;
      this.x = this.clientX;
      this.y = this.clientY;
      this.ctrlKey = !!ctrlKey;
      this.altKey = !!altKey;
      this.shiftKey = !!shiftKey;
      this.metaKey = !!metaKey;
      this.button = Number(button) || 0;
      this.relatedTarget = relatedTarget === undefined ? null : relatedTarget;
    }
  }

  class KeyboardEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.key = opts.key === undefined ? '' : String(opts.key);
      this.code = opts.code === undefined ? '' : String(opts.code);
      this.location = opts.location === undefined ? 0 : Number(opts.location) || 0;
      this.repeat = !!opts.repeat;
      this.isComposing = !!opts.isComposing;
      this.ctrlKey = !!opts.ctrlKey;
      this.shiftKey = !!opts.shiftKey;
      this.altKey = !!opts.altKey;
      this.metaKey = !!opts.metaKey;
      this.keyCode = opts.keyCode === undefined ? 0 : Number(opts.keyCode) || 0;
      this.charCode = opts.charCode === undefined ? 0 : Number(opts.charCode) || 0;
      this.which = opts.which === undefined ? this.keyCode : Number(opts.which) || 0;
    }
    getModifierState(key) {
      switch (String(key)) {
        case 'Control': return this.ctrlKey;
        case 'Shift': return this.shiftKey;
        case 'Alt': return this.altKey;
        case 'Meta': return this.metaKey;
        default: return false;
      }
    }
    initKeyboardEvent(type, bubbles, cancelable, view, key, location,
                      ctrlKey, altKey, shiftKey, metaKey, repeat) {
      this.initUIEvent(type, bubbles, cancelable, view, 0);
      this.key = key === undefined ? '' : String(key);
      this.location = Number(location) || 0;
      this.ctrlKey = !!ctrlKey;
      this.altKey = !!altKey;
      this.shiftKey = !!shiftKey;
      this.metaKey = !!metaKey;
      this.repeat = !!repeat;
    }
  }

  class ErrorEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.message = opts.message === undefined ? '' : String(opts.message);
      this.filename = opts.filename === undefined ? '' : String(opts.filename);
      this.lineno = opts.lineno === undefined ? 0 : Number(opts.lineno) || 0;
      this.colno = opts.colno === undefined ? 0 : Number(opts.colno) || 0;
      this.error = opts.error === undefined ? null : opts.error;
    }
  }

  class PromiseRejectionEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      if (opts.promise === undefined) {
        throw new TypeError("Failed to construct 'PromiseRejectionEvent': required member 'promise' is not present.");
      }
      this.promise = opts.promise;
      this.reason = opts.reason;
    }
  }

  class MessageEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.data = opts.data === undefined ? null : opts.data;
      this.origin = opts.origin === undefined ? '' : String(opts.origin);
      this.lastEventId = opts.lastEventId === undefined ? '' : String(opts.lastEventId);
      this.source = opts.source === undefined ? null : opts.source;
      this.ports = Array.isArray(opts.ports) ? opts.ports.slice() : [];
    }
  }

  class ProgressEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.lengthComputable = !!opts.lengthComputable;
      this.loaded = opts.loaded === undefined ? 0 : Number(opts.loaded) || 0;
      this.total = opts.total === undefined ? 0 : Number(opts.total) || 0;
    }
  }

  class EventTarget {
    addEventListener(type, callback, options) {
      addListener(targetKeyOf(this), String(type), callback, options);
    }
    removeEventListener(type, callback, options) {
      removeListener(targetKeyOf(this), String(type), callback, options);
    }
    dispatchEvent(event) {
      return !dispatchEventObject(this, event);
    }
  }

  function targetKeyOf(obj) {
    if (obj === windowObj || obj === WINDOW_TARGET) return WINDOW_TARGET;
    if (typeof documentObj !== 'undefined' && (obj === documentObj || obj === DOCUMENT_TARGET)) {
      return DOCUMENT_TARGET;
    }
    if (obj && typeof obj.__nodeId === 'number' && obj.__nodeId >= 0) return obj.__nodeId;
    return obj;
  }

  function normalizeOptions(options) {
    if (typeof options === 'boolean') return { capture: options, once: false, passive: false, signal: null };
    if (options && typeof options === 'object') {
      return {
        capture: !!options.capture,
        once: !!options.once,
        passive: !!options.passive,
        signal: options.signal || null,
      };
    }
    return { capture: false, once: false, passive: false, signal: null };
  }

  function bucket(targetKey, type, capture, create) {
    let byTarget = listeners.get(targetKey);
    if (!byTarget) {
      if (!create) return null;
      byTarget = new Map();
      listeners.set(targetKey, byTarget);
    }
    let byType = byTarget.get(type);
    if (!byType) {
      if (!create) return null;
      byType = { capture: [], bubble: [] };
      byTarget.set(type, byType);
    }
    return capture ? byType.capture : byType.bubble;
  }

  function addListener(targetKey, type, callback, options) {
    if (callback === null || callback === undefined) return;
    const isFn = typeof callback === 'function';
    const isObj = typeof callback === 'object' && typeof callback.handleEvent === 'function';
    if (!isFn && !isObj) return;
    const opt = normalizeOptions(options);
    if (opt.signal) {
      if (opt.signal.aborted) return;
      if (typeof opt.signal.addEventListener === 'function') {
        opt.signal.addEventListener('abort', function () {
          removeListener(targetKey, type, callback, options);
        }, { once: true });
      }
    }
    const list = bucket(targetKey, type, opt.capture, true);
    for (let i = 0; i < list.length; i++) {
      if (list[i].callback === callback) return;
    }
    list.push({ callback: callback, once: opt.once, passive: opt.passive });
  }

  function removeListener(targetKey, type, callback, options) {
    const opt = normalizeOptions(options);
    const list = bucket(targetKey, type, opt.capture, false);
    if (!list) return;
    for (let i = 0; i < list.length; i++) {
      if (list[i].callback === callback) {
        list.splice(i, 1);
        return;
      }
    }
  }

  function removeEntry(targetKey, type, capture, entry) {
    const list = bucket(targetKey, type, capture, false);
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
    const last = path[path.length - 1];
    if (DOCUMENT_TARGET >= 0 && last !== DOCUMENT_TARGET && __native.parentNode(last) === DOCUMENT_TARGET) {
      path.push(DOCUMENT_TARGET);
    }
    return path;
  }

  function wrapKey(key) {
    if (key === WINDOW_TARGET) return windowObj;
    if (key === DOCUMENT_TARGET) return documentObj;
    if (typeof key === 'number') return wrapNode(key);
    return key;
  }

  function reportListenerError(error) {
    let text;
    try {
      text = error && error.stack ? String(error.stack) : String(error);
    } catch (_e) {
      text = '[exception]';
    }
    try {
      __native.consoleLog('error', 'Uncaught ' + text);
    } catch (_e) {
      // ignore logging failures
    }
  }

  function createNativeEvent(type, bubbles, cancelable, detail) {
    if (detail && detail.mouse) {
      const m = detail.mouse;
      return new MouseEvent(type, {
        bubbles: !!bubbles,
        cancelable: !!cancelable,
        clientX: Number(m.x) || 0,
        clientY: Number(m.y) || 0,
        screenX: Number(m.x) || 0,
        screenY: Number(m.y) || 0,
        button: Number(m.button) || 0,
        buttons: 0,
        shiftKey: !!m.shiftKey,
        ctrlKey: !!m.ctrlKey,
        altKey: !!m.altKey,
        metaKey: !!m.metaKey,
      });
    }
    if (detail && detail.key) {
      const k = detail.key;
      return new KeyboardEvent(type, {
        bubbles: !!bubbles,
        cancelable: !!cancelable,
        key: k.key === undefined || k.key === null ? '' : String(k.key),
        code: k.code === undefined || k.code === null ? '' : String(k.code),
        shiftKey: !!k.shiftKey,
        ctrlKey: !!k.ctrlKey,
        altKey: !!k.altKey,
        metaKey: !!k.metaKey,
      });
    }
    return new Event(type, { bubbles: !!bubbles, cancelable: !!cancelable });
  }

  function dispatchEventObject(targetRef, event, trustedOverride) {
    if (event === null || event === undefined || typeof event !== 'object' || typeof event.type !== 'string') {
      throw new TypeError("Failed to execute 'dispatchEvent': parameter 1 is not of type 'Event'.");
    }
    if (event._dispatching) {
      throw new DOMException('The event is already being dispatched.', 'InvalidStateError');
    }
    let domId = null;
    let generic = null;
    if (targetRef === windowObj || targetRef === WINDOW_TARGET) {
      domId = WINDOW_TARGET;
    } else if (targetRef === documentObj || targetRef === DOCUMENT_TARGET) {
      domId = DOCUMENT_TARGET;
    } else if (typeof targetRef === 'number' && targetRef >= 0) {
      domId = targetRef;
    } else if (targetRef && typeof targetRef.__nodeId === 'number' && targetRef.__nodeId >= 0) {
      domId = targetRef.__nodeId;
    } else if (targetRef && typeof targetRef === 'object') {
      generic = targetRef;
    } else {
      throw new TypeError("Failed to execute 'dispatchEvent': invalid event target.");
    }
    event._dispatching = true;
    event._stopped = false;
    event._immediateStopped = false;
    event.eventPhase = 0;
    if (trustedOverride !== undefined) event.isTrusted = !!trustedOverride;

    let path = [];
    let connected = false;
    let targetWrap = null;
    if (domId === WINDOW_TARGET) {
      path = [WINDOW_TARGET];
      targetWrap = windowObj;
    } else if (domId !== null) {
      if (domId === DOCUMENT_TARGET) {
        path = [DOCUMENT_TARGET];
        connected = true;
        targetWrap = documentObj;
      } else {
        path = eventPath(domId);
        connected = path.indexOf(DOCUMENT_TARGET) >= 0;
        targetWrap = wrapNode(domId);
      }
    } else {
      path = [generic];
      targetWrap = generic;
    }
    event.target = targetWrap;
    event.srcElement = targetWrap;
    const wrappedPath = [];
    for (let i = 0; i < path.length; i++) wrappedPath.push(wrapKey(path[i]));
    if (connected && domId !== WINDOW_TARGET && wrappedPath[wrappedPath.length - 1] !== windowObj) {
      wrappedPath.push(windowObj);
    }
    event._path = wrappedPath;

    const targetKey = path[0];
    const invokeAt = function (key, capture) {
      if (event._immediateStopped) return;
      const handlerTarget = wrapKey(key);
      event.currentTarget = handlerTarget;
      const isTarget = key === targetKey;
      event.eventPhase = isTarget ? 2 : (capture ? 1 : 3);
      const list = bucket(key, event.type, capture, false);
      if (list && list.length > 0) {
        const snapshot = list.slice();
        for (let i = 0; i < snapshot.length; i++) {
          if (event._immediateStopped) break;
          const entry = snapshot[i];
          if (entry.once) removeEntry(key, event.type, capture, entry);
          const prevPassive = event._passive;
          event._passive = !!entry.passive;
          try {
            if (typeof entry.callback === 'function') {
              entry.callback.call(handlerTarget, event);
            } else {
              entry.callback.handleEvent(event);
            }
          } catch (err) {
            reportListenerError(err);
          }
          event._passive = prevPassive;
        }
      }
      if (!capture && !event._immediateStopped) {
        let handler = null;
        try {
          handler = handlerTarget ? handlerTarget['on' + event.type] : null;
        } catch (_e) {
          handler = null;
        }
        if (typeof handler === 'function') {
          try {
            const ret = handler.call(handlerTarget, event);
            if (ret === false) event.preventDefault();
          } catch (err) {
            reportListenerError(err);
          }
        }
      }
    };

    if (domId === WINDOW_TARGET) {
      invokeAt(WINDOW_TARGET, true);
      if (!event._stopped && !event._immediateStopped) invokeAt(WINDOW_TARGET, false);
    } else if (domId !== null) {
      if (connected) invokeAt(WINDOW_TARGET, true);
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
    } else {
      invokeAt(generic, true);
      if (!event._stopped && !event._immediateStopped) invokeAt(generic, false);
    }
    event.eventPhase = 0;
    event.currentTarget = null;
    event._dispatching = false;
    event._passive = false;
    return !!event.defaultPrevented;
  }

  function dispatchInternal(targetId, type, bubbles, cancelable, detail) {
    const event = createNativeEvent(String(type), !!bubbles, !!cancelable, detail);
    event.isTrusted = true;
    return dispatchEventObject(targetId, event, true);
  }

  windowObj.__browser_dispatch = function (targetId, type, bubbles, cancelable, detail) {
    return dispatchInternal(targetId, type, bubbles, cancelable, detail);
  };

  let readyState = 'loading';
  let perfTiming = null;
  let domContentLoadedDispatched = false;

  function markInteractive() {
    if (readyState !== 'loading') return;
    readyState = 'interactive';
    const start = Date.now();
    if (perfTiming) {
      perfTiming.domInteractive = start;
      perfTiming.domContentLoadedEventStart = start;
    }
  }

  function lifecycle(phase) {
    if (phase === 'interactive-ready') {
      markInteractive();
    } else if (phase === 'interactive') {
      if (domContentLoadedDispatched) return;
      markInteractive();
      domContentLoadedDispatched = true;
      const event = new Event('DOMContentLoaded', { bubbles: true, cancelable: false });
      event.isTrusted = true;
      dispatchEventObject(DOCUMENT_TARGET, event, true);
      if (perfTiming) perfTiming.domContentLoadedEventEnd = Date.now();
    } else if (phase === 'complete') {
      if (readyState === 'complete') return;
      readyState = 'complete';
      const start = Date.now();
      if (perfTiming) {
        perfTiming.domComplete = start;
        perfTiming.loadEventStart = start;
      }
      const event = new Event('load', { bubbles: false, cancelable: false });
      event.isTrusted = true;
      dispatchEventObject(WINDOW_TARGET, event, true);
      if (perfTiming) perfTiming.loadEventEnd = Date.now();
    }
  }
  windowObj.__browser_lifecycle = lifecycle;
  windowObj.__browser_has_pending_work = function () {
    return timers.size > 0;
  };

  // -------------------------------------------------------------------
  // MutationObserver
  // -------------------------------------------------------------------

  function MutationObserver(callback) {
    if (!(this instanceof MutationObserver)) {
      throw new TypeError("Failed to construct 'MutationObserver': Please use the 'new' operator.");
    }
    if (typeof callback !== 'function') {
      throw new TypeError("Failed to construct 'MutationObserver': parameter 1 is not a function.");
    }
    defineHidden(this, '_callback', callback, false);
    defineHidden(this, '_targets', [], true);
    defineHidden(this, '_queue', [], true);
    mutationObservers.push(this);
  }
  MutationObserver.prototype = Object.create(Object.prototype);
  Object.defineProperty(MutationObserver.prototype, 'constructor', {
    value: MutationObserver, writable: true, enumerable: false, configurable: true,
  });
  MutationObserver.prototype.observe = function (target, options) {
    if (!target || typeof target !== 'object' || typeof target.__nodeId !== 'number') {
      throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 1 is not of type 'Node'.");
    }
    if (!options || typeof options !== 'object') {
      throw new TypeError("Failed to execute 'observe' on 'MutationObserver': parameter 2 is not of type 'MutationObserverInit'.");
    }
    const opts = {
      childList: !!options.childList,
      attributes: options.attributes === undefined ? !!(options.attributeOldValue || options.attributeFilter) : !!options.attributes,
      characterData: options.characterData === undefined ? !!options.characterDataOldValue : !!options.characterData,
      subtree: !!options.subtree,
      attributeOldValue: !!options.attributeOldValue,
      characterDataOldValue: !!options.characterDataOldValue,
      attributeFilter: Array.isArray(options.attributeFilter) ? options.attributeFilter.map(function (v) { return String(v).toLowerCase(); }) : null,
    };
    if (!opts.childList && !opts.attributes && !opts.characterData) {
      throw new TypeError("Failed to execute 'observe' on 'MutationObserver': At least one of childList, attributes, or characterData must be true.");
    }
    this._targets = this._targets.filter(function (entry) { return entry.target !== target; });
    this._targets.push({ target: target, options: opts });
  };
  MutationObserver.prototype.takeRecords = function () {
    const records = this._queue;
    this._queue = [];
    return records;
  };
  MutationObserver.prototype.disconnect = function () {
    this._targets = [];
    this._queue = [];
  };

  function queueMutationRecord(target, type, init) {
    if (mutationObservers.length === 0 || !target) return;
    let queuedAny = false;
    const addedNodes = init && init.addedNodes ? init.addedNodes.slice() : [];
    const removedNodes = init && init.removedNodes ? init.removedNodes.slice() : [];
    const previousSibling = init && init.previousSibling ? init.previousSibling : null;
    const nextSibling = init && init.nextSibling ? init.nextSibling : null;
    const attributeName = init && init.attributeName !== undefined ? String(init.attributeName) : null;
    const oldValue = init && init.oldValue !== undefined ? init.oldValue : null;
    for (let i = 0; i < mutationObservers.length; i++) {
      const observer = mutationObservers[i];
      let matched = false;
      for (let j = 0; j < observer._targets.length; j++) {
        const entry = observer._targets[j];
        const isTarget = entry.target === target;
        const inSubtree = entry.options.subtree && typeof entry.target.contains === 'function' && entry.target.contains(target);
        if (!isTarget && !inSubtree) continue;
        const opts = entry.options;
        if (type === 'childList' && !opts.childList) continue;
        if (type === 'attributes') {
          if (!opts.attributes) continue;
          if (opts.attributeFilter && opts.attributeFilter.indexOf(String(attributeName || '').toLowerCase()) < 0) continue;
        }
        if (type === 'characterData' && !opts.characterData) continue;
        matched = true;
        break;
      }
      if (!matched) continue;
      observer._queue.push({
        type: type,
        target: target,
        addedNodes: addedNodes,
        removedNodes: removedNodes,
        previousSibling: previousSibling,
        nextSibling: nextSibling,
        attributeName: attributeName,
        attributeNamespace: null,
        oldValue: oldValue,
      });
      queuedAny = true;
    }
    if (queuedAny && !mutationFlushScheduled) {
      mutationFlushScheduled = true;
      Promise.resolve().then(function () {
        mutationFlushScheduled = false;
        const observers = mutationObservers.slice();
        for (let i = 0; i < observers.length; i++) {
          const observer = observers[i];
          if (!observer._queue.length) continue;
          const records = observer._queue;
          observer._queue = [];
          try {
            observer._callback.call(observer, records, observer);
          } catch (err) {
            reportListenerError(err);
          }
        }
      });
    }
  }

  function notifyAttributeMutation(nodeId, name, oldValue) {
    queueMutationRecord(wrapNode(nodeId), 'attributes', {
      attributeName: String(name).toLowerCase(),
      oldValue: oldValue === null || oldValue === undefined ? null : String(oldValue),
    });
  }

  // -------------------------------------------------------------------
  // Node wrappers
  // -------------------------------------------------------------------

  function isFragment(value) {
    return !!(value && typeof value === 'object' && value.__fragment === true);
  }

  function detachWrapper(wrapper) {
    if (fragmentOf.has(wrapper)) {
      const frag = fragmentOf.get(wrapper);
      const idx = frag.__children.indexOf(wrapper);
      const prev = idx > 0 ? frag.__children[idx - 1] : null;
      const next = idx >= 0 && idx + 1 < frag.__children.length ? frag.__children[idx + 1] : null;
      if (idx >= 0) frag.__children.splice(idx, 1);
      fragmentOf.delete(wrapper);
      if (idx >= 0) {
        queueMutationRecord(frag, 'childList', {
          removedNodes: [wrapper],
          previousSibling: prev,
          nextSibling: next,
        });
      }
      return true;
    }
    if (wrapper && typeof wrapper.__nodeId === 'number' && wrapper.__nodeId >= 0) {
      const parentId = __native.parentNode(wrapper.__nodeId);
      if (parentId >= 0) {
        const parentWrap = wrapNode(parentId);
        const prev = wrapper.previousSibling;
        const next = wrapper.nextSibling;
        __native.removeNode(wrapper.__nodeId);
        queueMutationRecord(parentWrap, 'childList', {
          removedNodes: [wrapper],
          previousSibling: prev,
          nextSibling: next,
        });
        return true;
      }
    }
    return false;
  }

  function toNode(value) {
    if (typeof value === 'string') return documentObj.createTextNode(value);
    return value;
  }

  const NODE_PROTO = {
    get nodeType() {
      const id = nodeIdOf(this);
      if (id === DOCUMENT_TARGET) return 9;
      return __native.isElement(id) ? 1 : 3;
    },
    get tagName() {
      const id = nodeIdOf(this);
      if (id === DOCUMENT_TARGET) return null;
      const t = __native.tagName(id);
      return t === undefined || t === null ? null : String(t).toUpperCase();
    },
    get nodeName() {
      const id = nodeIdOf(this);
      if (id === DOCUMENT_TARGET) return '#document';
      const t = __native.tagName(id);
      return t === undefined || t === null ? '#text' : String(t).toUpperCase();
    },
    get localName() {
      const id = nodeIdOf(this);
      const t = __native.tagName(id);
      return t === undefined || t === null ? null : String(t);
    },
    get namespaceURI() {
      const id = nodeIdOf(this);
      if (id === DOCUMENT_TARGET) return null;
      const ns = __native.namespaceURI(id);
      if (ns !== undefined && ns !== null) return String(ns);
      return __native.isElement(id) ? 'http://www.w3.org/1999/xhtml' : null;
    },
    get prefix() {
      return null;
    },
    get ownerDocument() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? null : documentObj;
    },
    get nodeValue() {
      const id = nodeIdOf(this);
      return __native.isElement(id) || id === DOCUMENT_TARGET ? null : this.textContent;
    },
    set nodeValue(value) {
      const id = nodeIdOf(this);
      if (!__native.isElement(id) && id !== DOCUMENT_TARGET) {
        __native.setTextContent(id, asString(value));
      }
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
    set innerText(value) {
      this.textContent = value;
    },
    set textContent(value) {
      const id = nodeIdOf(this);
      const text = asString(value);
      if (__native.isElement(id)) {
        const oldKids = this.childNodes;
        __native.setTextContent(id, text);
        const newKids = this.childNodes;
        queueMutationRecord(this, 'childList', {
          addedNodes: newKids,
          removedNodes: oldKids,
          previousSibling: null,
          nextSibling: null,
        });
      } else {
        const old = attrOrNull(__native.textContent(id)) || '';
        __native.setTextContent(id, text);
        if (old !== text) queueMutationRecord(this, 'characterData', { oldValue: old });
      }
    },
    get innerHTML() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.innerHTML(id));
    },
    set innerHTML(value) {
      const id = nodeIdOf(this);
      const oldKids = this.childNodes.slice();
      purgeSubtree(id);
      __native.setInnerHTML(id, asString(value));
      const newKids = this.childNodes;
      queueMutationRecord(this, 'childList', {
        addedNodes: newKids,
        removedNodes: oldKids,
        previousSibling: null,
        nextSibling: null,
      });
    },
    get parentNode() {
      if (fragmentOf.has(this)) return fragmentOf.get(this);
      const id = nodeIdOf(this);
      return wrapNode(__native.parentNode(id));
    },
    get parentElement() {
      const p = this.parentNode;
      return p && p.nodeType === 1 ? p : null;
    },
    get childNodes() {
      const id = nodeIdOf(this);
      return __native.childNodes(id).map(wrapNode);
    },
    get children() {
      const id = nodeIdOf(this);
      return __native.childNodes(id)
        .filter(function (k) { return __native.isElement(k); })
        .map(wrapNode);
    },
    get childElementCount() {
      return this.children.length;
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
      if (fragmentOf.has(this)) {
        const arr = fragmentOf.get(this).__children;
        const i = arr.indexOf(this);
        return i >= 0 && i + 1 < arr.length ? arr[i + 1] : null;
      }
      const id = nodeIdOf(this);
      return wrapNode(__native.nextSibling(id));
    },
    get previousSibling() {
      if (fragmentOf.has(this)) {
        const arr = fragmentOf.get(this).__children;
        const i = arr.indexOf(this);
        return i > 0 ? arr[i - 1] : null;
      }
      const id = nodeIdOf(this);
      return wrapNode(__native.previousSibling(id));
    },
    get nextElementSibling() {
      let cur = this.nextSibling;
      let guard = 0;
      while (cur && guard++ < 200000) {
        if (cur.nodeType === 1) return cur;
        cur = cur.nextSibling;
      }
      return null;
    },
    get previousElementSibling() {
      let cur = this.previousSibling;
      let guard = 0;
      while (cur && guard++ < 200000) {
        if (cur.nodeType === 1) return cur;
        cur = cur.previousSibling;
      }
      return null;
    },
    get isConnected() {
      const id = nodeIdOf(this);
      return isConnectedId(id);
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
      if (isFragment(child)) {
        const items = child.__children.slice();
        for (let i = 0; i < items.length; i++) {
          fragmentOf.delete(items[i]);
        }
        child.__children.length = 0;
        for (let i = 0; i < items.length; i++) this.appendChild(items[i]);
        return child;
      }
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      detachWrapper(child);
      const prev = this.lastChild;
      if (__native.appendChild(id, childId)) {
        queueMutationRecord(this, 'childList', {
          addedNodes: [child],
          previousSibling: prev,
          nextSibling: null,
        });
        return child;
      }
      return null;
    },
    insertBefore(child, reference) {
      if (isFragment(child)) {
        const items = child.__children.slice();
        for (let i = 0; i < items.length; i++) fragmentOf.delete(items[i]);
        child.__children.length = 0;
        for (let i = 0; i < items.length; i++) this.insertBefore(items[i], reference);
        return child;
      }
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      const refId = reference === undefined || reference === null ? undefined : unwrapNode(reference);
      detachWrapper(child);
      const prev = reference === undefined || reference === null ? this.lastChild : reference.previousSibling;
      const next = reference === undefined || reference === null ? null : reference;
      if (__native.insertBefore(id, childId, refId)) {
        queueMutationRecord(this, 'childList', {
          addedNodes: [child],
          previousSibling: prev,
          nextSibling: next,
        });
        return child;
      }
      return null;
    },
    removeChild(child) {
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      const prev = child.previousSibling;
      const next = child.nextSibling;
      if (__native.removeChild(id, childId)) {
        queueMutationRecord(this, 'childList', {
          removedNodes: [child],
          previousSibling: prev,
          nextSibling: next,
        });
        return child;
      }
      return null;
    },
    replaceChild(newChild, oldChild) {
      this.insertBefore(newChild, oldChild);
      return this.removeChild(oldChild);
    },
    remove() {
      detachWrapper(this);
    },
    append(...items) {
      for (let i = 0; i < items.length; i++) this.appendChild(toNode(items[i]));
    },
    prepend(...items) {
      const ref = this.firstChild;
      for (let i = 0; i < items.length; i++) this.insertBefore(toNode(items[i]), ref);
    },
    replaceChildren(...items) {
      const kids = this.childNodes.slice();
      for (let i = 0; i < kids.length; i++) this.removeChild(kids[i]);
      for (let i = 0; i < items.length; i++) this.appendChild(toNode(items[i]));
    },
    insertAdjacentHTML(position, text) {
      const pos = String(position).toLowerCase();
      const temp = documentObj.createElement('div');
      temp.innerHTML = asString(text);
      const nodes = temp.childNodes.slice();
      if (pos === 'beforebegin') {
        const p = this.parentNode;
        if (p) for (let i = 0; i < nodes.length; i++) p.insertBefore(nodes[i], this);
      } else if (pos === 'afterbegin') {
        const ref = this.firstChild;
        for (let i = 0; i < nodes.length; i++) this.insertBefore(nodes[i], ref);
      } else if (pos === 'beforeend') {
        for (let i = 0; i < nodes.length; i++) this.appendChild(nodes[i]);
      } else if (pos === 'afterend') {
        const p = this.parentNode;
        if (p) {
          const ref = this.nextSibling;
          for (let i = 0; i < nodes.length; i++) p.insertBefore(nodes[i], ref);
        }
      } else {
        throw new DOMException('Invalid position', 'SyntaxError');
      }
    },
    insertAdjacentElement(position, element) {
      const pos = String(position).toLowerCase();
      if (pos === 'beforebegin') {
        const p = this.parentNode;
        if (p) p.insertBefore(element, this);
      } else if (pos === 'afterbegin') {
        this.insertBefore(element, this.firstChild);
      } else if (pos === 'beforeend') {
        this.appendChild(element);
      } else if (pos === 'afterend') {
        const p = this.parentNode;
        if (p) p.insertBefore(element, this.nextSibling);
      } else {
        throw new DOMException('Invalid position', 'SyntaxError');
      }
      return element;
    },
    contains(other) {
      if (other === null || other === undefined) return false;
      let cur = other;
      let guard = 0;
      while (cur && guard++ < 200000) {
        if (cur === this) return true;
        cur = cur.parentNode;
      }
      return false;
    },
    getRootNode() {
      let cur = this;
      let guard = 0;
      while (cur && cur.parentNode && guard++ < 200000) cur = cur.parentNode;
      return cur;
    },
    cloneNode(deep) {
      const id = nodeIdOf(this);
      const tag = __native.tagName(id);
      if (tag === undefined || tag === null) {
        return documentObj.createTextNode(this.textContent || '');
      }
      const ns = this.namespaceURI;
      const clone = ns && ns !== 'http://www.w3.org/1999/xhtml'
        ? documentObj.createElementNS(ns, String(tag))
        : documentObj.createElement(String(tag));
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
    matches(selector) {
      if (selector === undefined || selector === null) return false;
      const id = nodeIdOf(this);
      return __native.isElement(id) && selectorMatches(id, String(selector));
    },
    closest(selector) {
      if (selector === undefined || selector === null) return null;
      let cur = this;
      let guard = 0;
      while (cur && guard++ < 200000) {
        if (cur.nodeType === 1 && cur.matches(selector)) return cur;
        cur = cur.parentNode;
      }
      return null;
    },
    querySelector(selector) {
      if (selector === undefined || selector === null) return null;
      const all = this.querySelectorAll(selector);
      return all.length > 0 ? all[0] : null;
    },
    querySelectorAll(selector) {
      if (selector === undefined || selector === null) return [];
      const id = nodeIdOf(this);
      return querySelectorAllFromIds(__native.childNodes(id), String(selector));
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
    getElementsByClassName(cls) {
      const id = nodeIdOf(this);
      const want = String(cls).trim().split(/\s+/).filter(Boolean);
      if (want.length === 0) return [];
      const out = [];
      const stack = __native.childNodes(id).slice().reverse();
      let guard = 0;
      while (stack.length > 0 && guard++ < 200000) {
        const cur = stack.pop();
        if (__native.isElement(cur)) {
          const raw = __native.getClassList(cur);
          const classes = raw === undefined || raw === null ? [] : String(raw).split(/\s+/);
          let all = true;
          for (let i = 0; i < want.length; i++) {
            if (classes.indexOf(want[i]) < 0) { all = false; break; }
          }
          if (all) out.push(wrapNode(cur));
          const kids = __native.childNodes(cur);
          for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
        }
      }
      return out;
    },
    getAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return null;
      return attrOrNull(__native.getAttribute(id, String(name)));
    },
    getAttributeNames() {
      const id = nodeIdOf(this);
      return __native.getAttributeNames(id).map(String);
    },
    setAttribute(name, value) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return;
      const key = String(name);
      const old = attrOrNull(__native.getAttribute(id, key));
      __native.setAttribute(id, key, String(value));
      notifyAttributeMutation(id, key, old);
    },
    removeAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return;
      const key = String(name);
      const old = attrOrNull(__native.getAttribute(id, key));
      __native.removeAttribute(id, key);
      if (old !== null) notifyAttributeMutation(id, key, old);
    },
    toggleAttribute(name, force) {
      const id = nodeIdOf(this);
      const key = String(name);
      const has = !!__native.hasAttribute(id, key);
      const want = force === undefined ? !has : !!force;
      if (want && !has) this.setAttribute(key, '');
      if (!want && has) this.removeAttribute(key);
      return want;
    },
    hasAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return false;
      return !!__native.hasAttribute(id, String(name));
    },
    addEventListener(type, callback, options) {
      addListener(targetKeyOf(this), String(type), callback, options);
    },
    removeEventListener(type, callback, options) {
      removeListener(targetKeyOf(this), String(type), callback, options);
    },
    dispatchEvent(event) {
      return !dispatchEventObject(this, event);
    },
    click() {
      const event = new MouseEvent('click', {
        bubbles: true,
        cancelable: true,
        clientX: 0,
        clientY: 0,
        button: 0,
      });
      dispatchEventObject(this, event, false);
    },
    toString() {
      const id = nodeIdOf(this);
      if (id === DOCUMENT_TARGET) return '[object HTMLDocument]';
      const t = __native.tagName(id);
      if (t === undefined || t === null) return this.textContent || '';
      return '[object ' + String(t).toUpperCase() + 'Element]';
    },
  };

  function Node() {
    throw new TypeError('Illegal constructor');
  }
  Object.setPrototypeOf(NODE_PROTO, EventTarget.prototype);
  Object.defineProperty(NODE_PROTO, 'constructor', {
    value: Node, writable: true, enumerable: false, configurable: true,
  });
  Node.prototype = NODE_PROTO;

  function Element() {
    throw new TypeError('Illegal constructor');
  }
  Element.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(Element.prototype, 'constructor', {
    value: Element, writable: true, enumerable: false, configurable: true,
  });

  function HTMLElement() {
    throw new TypeError('Illegal constructor');
  }
  HTMLElement.prototype = Object.create(Element.prototype);
  Object.defineProperty(HTMLElement.prototype, 'constructor', {
    value: HTMLElement, writable: true, enumerable: false, configurable: true,
  });

  function DOMRectReadOnly(x, y, width, height) {
    if (!(this instanceof DOMRectReadOnly)) {
      throw new TypeError("Failed to construct 'DOMRectReadOnly': Please use the 'new' operator.");
    }
    defineHidden(this, '_x', Number(x) || 0, true);
    defineHidden(this, '_y', Number(y) || 0, true);
    defineHidden(this, '_width', Number(width) || 0, true);
    defineHidden(this, '_height', Number(height) || 0, true);
  }
  Object.defineProperties(DOMRectReadOnly.prototype, {
    x: { configurable: true, enumerable: true, get: function () { return this._x; } },
    y: { configurable: true, enumerable: true, get: function () { return this._y; } },
    width: { configurable: true, enumerable: true, get: function () { return this._width; } },
    height: { configurable: true, enumerable: true, get: function () { return this._height; } },
    top: { configurable: true, enumerable: true, get: function () { return Math.min(this._y, this._y + this._height); } },
    right: { configurable: true, enumerable: true, get: function () { return Math.max(this._x, this._x + this._width); } },
    bottom: { configurable: true, enumerable: true, get: function () { return Math.max(this._y, this._y + this._height); } },
    left: { configurable: true, enumerable: true, get: function () { return Math.min(this._x, this._x + this._width); } },
    toJSON: {
      configurable: true, enumerable: true,
      value: function () {
        return { x: this.x, y: this.y, width: this.width, height: this.height, top: this.top, right: this.right, bottom: this.bottom, left: this.left };
      },
    },
  });
  DOMRectReadOnly.fromRect = function (rect) {
    const r = rect && typeof rect === 'object' ? rect : {};
    return new DOMRectReadOnly(
      Number(r.x) || 0,
      Number(r.y) || 0,
      Number(r.width) || 0,
      Number(r.height) || 0
    );
  };

  function DOMRect(x, y, width, height) {
    if (!(this instanceof DOMRect)) return new DOMRect(x, y, width, height);
    DOMRectReadOnly.call(this, x, y, width, height);
  }
  DOMRect.prototype = Object.create(DOMRectReadOnly.prototype);
  Object.defineProperty(DOMRect.prototype, 'constructor', {
    value: DOMRect, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(DOMRect.prototype, {
    x: {
      configurable: true, enumerable: true,
      get: function () { return this._x; },
      set: function (value) { this._x = Number(value) || 0; },
    },
    y: {
      configurable: true, enumerable: true,
      get: function () { return this._y; },
      set: function (value) { this._y = Number(value) || 0; },
    },
    width: {
      configurable: true, enumerable: true,
      get: function () { return this._width; },
      set: function (value) { this._width = Number(value) || 0; },
    },
    height: {
      configurable: true, enumerable: true,
      get: function () { return this._height; },
      set: function (value) { this._height = Number(value) || 0; },
    },
  });
  DOMRect.fromRect = function (rect) {
    const r = rect && typeof rect === 'object' ? rect : {};
    return new DOMRect(
      Number(r.x) || 0,
      Number(r.y) || 0,
      Number(r.width) || 0,
      Number(r.height) || 0
    );
  };

  function makeElementConstructor(name, baseProto) {
    const Ctor = function () {
      throw new TypeError('Illegal constructor');
    };
    Object.defineProperty(Ctor, 'name', { value: name, configurable: true });
    Ctor.prototype = Object.create(baseProto);
    Object.defineProperty(Ctor.prototype, 'constructor', {
      value: Ctor, writable: true, enumerable: false, configurable: true,
    });
    return Ctor;
  }

  const HTMLUnknownElement = makeElementConstructor('HTMLUnknownElement', HTMLElement.prototype);
  const HTMLAnchorElement = makeElementConstructor('HTMLAnchorElement', HTMLElement.prototype);
  const HTMLAreaElement = makeElementConstructor('HTMLAreaElement', HTMLElement.prototype);
  const HTMLMediaElement = makeElementConstructor('HTMLMediaElement', HTMLElement.prototype);
  const HTMLAudioElement = makeElementConstructor('HTMLAudioElement', HTMLMediaElement.prototype);
  const HTMLBaseElement = makeElementConstructor('HTMLBaseElement', HTMLElement.prototype);
  const HTMLBodyElement = makeElementConstructor('HTMLBodyElement', HTMLElement.prototype);
  const HTMLBRElement = makeElementConstructor('HTMLBRElement', HTMLElement.prototype);
  const HTMLButtonElement = makeElementConstructor('HTMLButtonElement', HTMLElement.prototype);
  const HTMLCanvasElement = makeElementConstructor('HTMLCanvasElement', HTMLElement.prototype);
  const HTMLDataElement = makeElementConstructor('HTMLDataElement', HTMLElement.prototype);
  const HTMLDataListElement = makeElementConstructor('HTMLDataListElement', HTMLElement.prototype);
  const HTMLDetailsElement = makeElementConstructor('HTMLDetailsElement', HTMLElement.prototype);
  const HTMLDialogElement = makeElementConstructor('HTMLDialogElement', HTMLElement.prototype);
  const HTMLDivElement = makeElementConstructor('HTMLDivElement', HTMLElement.prototype);
  const HTMLDListElement = makeElementConstructor('HTMLDListElement', HTMLElement.prototype);
  const HTMLEmbedElement = makeElementConstructor('HTMLEmbedElement', HTMLElement.prototype);
  const HTMLFieldSetElement = makeElementConstructor('HTMLFieldSetElement', HTMLElement.prototype);
  const HTMLFormElement = makeElementConstructor('HTMLFormElement', HTMLElement.prototype);
  const HTMLHeadElement = makeElementConstructor('HTMLHeadElement', HTMLElement.prototype);
  const HTMLHeadingElement = makeElementConstructor('HTMLHeadingElement', HTMLElement.prototype);
  const HTMLHRElement = makeElementConstructor('HTMLHRElement', HTMLElement.prototype);
  const HTMLHtmlElement = makeElementConstructor('HTMLHtmlElement', HTMLElement.prototype);
  const HTMLIFrameElement = makeElementConstructor('HTMLIFrameElement', HTMLElement.prototype);
  const HTMLImageElement = makeElementConstructor('HTMLImageElement', HTMLElement.prototype);
  const HTMLInputElement = makeElementConstructor('HTMLInputElement', HTMLElement.prototype);
  const HTMLLabelElement = makeElementConstructor('HTMLLabelElement', HTMLElement.prototype);
  const HTMLLegendElement = makeElementConstructor('HTMLLegendElement', HTMLElement.prototype);
  const HTMLLIElement = makeElementConstructor('HTMLLIElement', HTMLElement.prototype);
  const HTMLLinkElement = makeElementConstructor('HTMLLinkElement', HTMLElement.prototype);
  const HTMLMapElement = makeElementConstructor('HTMLMapElement', HTMLElement.prototype);
  const HTMLMenuElement = makeElementConstructor('HTMLMenuElement', HTMLElement.prototype);
  const HTMLMetaElement = makeElementConstructor('HTMLMetaElement', HTMLElement.prototype);
  const HTMLMeterElement = makeElementConstructor('HTMLMeterElement', HTMLElement.prototype);
  const HTMLModElement = makeElementConstructor('HTMLModElement', HTMLElement.prototype);
  const HTMLObjectElement = makeElementConstructor('HTMLObjectElement', HTMLElement.prototype);
  const HTMLOListElement = makeElementConstructor('HTMLOListElement', HTMLElement.prototype);
  const HTMLOptGroupElement = makeElementConstructor('HTMLOptGroupElement', HTMLElement.prototype);
  const HTMLOptionElement = makeElementConstructor('HTMLOptionElement', HTMLElement.prototype);
  const HTMLOutputElement = makeElementConstructor('HTMLOutputElement', HTMLElement.prototype);
  const HTMLParagraphElement = makeElementConstructor('HTMLParagraphElement', HTMLElement.prototype);
  const HTMLPictureElement = makeElementConstructor('HTMLPictureElement', HTMLElement.prototype);
  const HTMLPreElement = makeElementConstructor('HTMLPreElement', HTMLElement.prototype);
  const HTMLProgressElement = makeElementConstructor('HTMLProgressElement', HTMLElement.prototype);
  const HTMLQuoteElement = makeElementConstructor('HTMLQuoteElement', HTMLElement.prototype);
  const HTMLScriptElement = makeElementConstructor('HTMLScriptElement', HTMLElement.prototype);
  const HTMLSelectElement = makeElementConstructor('HTMLSelectElement', HTMLElement.prototype);
  const HTMLSlotElement = makeElementConstructor('HTMLSlotElement', HTMLElement.prototype);
  const HTMLSourceElement = makeElementConstructor('HTMLSourceElement', HTMLElement.prototype);
  const HTMLSpanElement = makeElementConstructor('HTMLSpanElement', HTMLElement.prototype);
  const HTMLStyleElement = makeElementConstructor('HTMLStyleElement', HTMLElement.prototype);
  const HTMLTableCaptionElement = makeElementConstructor('HTMLTableCaptionElement', HTMLElement.prototype);
  const HTMLTableCellElement = makeElementConstructor('HTMLTableCellElement', HTMLElement.prototype);
  const HTMLTableColElement = makeElementConstructor('HTMLTableColElement', HTMLElement.prototype);
  const HTMLTableElement = makeElementConstructor('HTMLTableElement', HTMLElement.prototype);
  const HTMLTableRowElement = makeElementConstructor('HTMLTableRowElement', HTMLElement.prototype);
  const HTMLTableSectionElement = makeElementConstructor('HTMLTableSectionElement', HTMLElement.prototype);
  const HTMLTemplateElement = makeElementConstructor('HTMLTemplateElement', HTMLElement.prototype);
  const HTMLTextAreaElement = makeElementConstructor('HTMLTextAreaElement', HTMLElement.prototype);
  const HTMLTimeElement = makeElementConstructor('HTMLTimeElement', HTMLElement.prototype);
  const HTMLTitleElement = makeElementConstructor('HTMLTitleElement', HTMLElement.prototype);
  const HTMLTrackElement = makeElementConstructor('HTMLTrackElement', HTMLElement.prototype);
  const HTMLUListElement = makeElementConstructor('HTMLUListElement', HTMLElement.prototype);
  const HTMLVideoElement = makeElementConstructor('HTMLVideoElement', HTMLMediaElement.prototype);

  const SVGElement = makeElementConstructor('SVGElement', Element.prototype);
  const SVGGraphicsElement = makeElementConstructor('SVGGraphicsElement', SVGElement.prototype);
  const SVGSVGElement = makeElementConstructor('SVGSVGElement', SVGGraphicsElement.prototype);
  const SVGGElement = makeElementConstructor('SVGGElement', SVGGraphicsElement.prototype);
  const SVGPathElement = makeElementConstructor('SVGPathElement', SVGGraphicsElement.prototype);
  const SVGTextElement = makeElementConstructor('SVGTextElement', SVGGraphicsElement.prototype);
  const SVGImageElement = makeElementConstructor('SVGImageElement', SVGGraphicsElement.prototype);
  const SVGGeometryElement = makeElementConstructor('SVGGeometryElement', SVGGraphicsElement.prototype);
  const MathMLElement = makeElementConstructor('MathMLElement', Element.prototype);

  const HTML_TAG_PROTOTYPES = Object.create(null);
  const HTML_TAG_CONSTRUCTORS = [
    ['a', HTMLAnchorElement], ['area', HTMLAreaElement], ['audio', HTMLAudioElement],
    ['base', HTMLBaseElement], ['body', HTMLBodyElement], ['br', HTMLBRElement],
    ['button', HTMLButtonElement], ['canvas', HTMLCanvasElement], ['data', HTMLDataElement],
    ['datalist', HTMLDataListElement], ['details', HTMLDetailsElement], ['dialog', HTMLDialogElement],
    ['div', HTMLDivElement], ['dl', HTMLDListElement], ['embed', HTMLEmbedElement],
    ['fieldset', HTMLFieldSetElement], ['form', HTMLFormElement], ['head', HTMLHeadElement],
    ['h1', HTMLHeadingElement], ['h2', HTMLHeadingElement], ['h3', HTMLHeadingElement],
    ['h4', HTMLHeadingElement], ['h5', HTMLHeadingElement], ['h6', HTMLHeadingElement],
    ['hr', HTMLHRElement], ['html', HTMLHtmlElement], ['iframe', HTMLIFrameElement],
    ['img', HTMLImageElement], ['input', HTMLInputElement], ['label', HTMLLabelElement],
    ['legend', HTMLLegendElement], ['li', HTMLLIElement], ['link', HTMLLinkElement],
    ['map', HTMLMapElement], ['menu', HTMLMenuElement], ['meta', HTMLMetaElement],
    ['meter', HTMLMeterElement], ['del', HTMLModElement], ['ins', HTMLModElement],
    ['object', HTMLObjectElement], ['ol', HTMLOListElement], ['optgroup', HTMLOptGroupElement],
    ['option', HTMLOptionElement], ['output', HTMLOutputElement], ['p', HTMLParagraphElement],
    ['picture', HTMLPictureElement], ['pre', HTMLPreElement], ['progress', HTMLProgressElement],
    ['blockquote', HTMLQuoteElement], ['q', HTMLQuoteElement], ['script', HTMLScriptElement],
    ['select', HTMLSelectElement], ['slot', HTMLSlotElement], ['source', HTMLSourceElement],
    ['span', HTMLSpanElement], ['style', HTMLStyleElement], ['caption', HTMLTableCaptionElement],
    ['td', HTMLTableCellElement], ['th', HTMLTableCellElement], ['col', HTMLTableColElement],
    ['colgroup', HTMLTableColElement], ['table', HTMLTableElement], ['tr', HTMLTableRowElement],
    ['thead', HTMLTableSectionElement], ['tbody', HTMLTableSectionElement],
    ['tfoot', HTMLTableSectionElement], ['template', HTMLTemplateElement],
    ['textarea', HTMLTextAreaElement], ['time', HTMLTimeElement], ['title', HTMLTitleElement],
    ['track', HTMLTrackElement], ['ul', HTMLUListElement], ['video', HTMLVideoElement],
  ];
  for (let i = 0; i < HTML_TAG_CONSTRUCTORS.length; i++) {
    HTML_TAG_PROTOTYPES[HTML_TAG_CONSTRUCTORS[i][0]] = HTML_TAG_CONSTRUCTORS[i][1].prototype;
  }
  const SVG_TAG_PROTOTYPES = Object.create(null);
  SVG_TAG_PROTOTYPES['g'] = SVGGElement.prototype;
  SVG_TAG_PROTOTYPES['path'] = SVGPathElement.prototype;
  SVG_TAG_PROTOTYPES['text'] = SVGTextElement.prototype;
  SVG_TAG_PROTOTYPES['image'] = SVGImageElement.prototype;
  SVG_TAG_PROTOTYPES['circle'] = SVGGeometryElement.prototype;
  SVG_TAG_PROTOTYPES['ellipse'] = SVGGeometryElement.prototype;
  SVG_TAG_PROTOTYPES['line'] = SVGGeometryElement.prototype;
  SVG_TAG_PROTOTYPES['polygon'] = SVGGeometryElement.prototype;
  SVG_TAG_PROTOTYPES['polyline'] = SVGGeometryElement.prototype;
  SVG_TAG_PROTOTYPES['rect'] = SVGGeometryElement.prototype;

  Object.defineProperties(Element.prototype, {
    getBoundingClientRect: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const id = nodeIdOf(this);
        const raw = __native.nodeRect(id);
        if (!raw || raw.length < 4) return new DOMRect(0, 0, 0, 0);
        const sx = Number(__native.scrollX()) || 0;
        const sy = Number(__native.scrollY()) || 0;
        return new DOMRect(
          Number(raw[0]) - sx,
          Number(raw[1]) - sy,
          Number(raw[2]),
          Number(raw[3])
        );
      },
    },
    getClientRects: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const id = nodeIdOf(this);
        const raw = __native.nodeRects(id);
        const sx = Number(__native.scrollX()) || 0;
        const sy = Number(__native.scrollY()) || 0;
        const out = [];
        for (let i = 0; i + 3 < raw.length; i += 4) {
          out.push(new DOMRect(
            Number(raw[i]) - sx,
            Number(raw[i + 1]) - sy,
            Number(raw[i + 2]),
            Number(raw[i + 3])
          ));
        }
        Object.defineProperty(out, 'item', {
          value: function (index) {
            const n = Number(index);
            return n >= 0 && n < out.length ? out[n] : null;
          },
          enumerable: false, configurable: true, writable: true,
        });
        return out;
      },
    },
  });

  function Text() {
    throw new TypeError('Illegal constructor');
  }
  Text.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(Text.prototype, 'constructor', {
    value: Text, writable: true, enumerable: false, configurable: true,
  });

  function Document() {
    throw new TypeError('Illegal constructor');
  }
  Document.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(Document.prototype, 'constructor', {
    value: Document, writable: true, enumerable: false, configurable: true,
  });

  function reflectString(proto, prop, attr) {
    const attrName = attr === undefined ? prop.toLowerCase() : attr;
    Object.defineProperty(proto, prop, {
      configurable: true,
      enumerable: true,
      get() {
        const id = nodeIdOf(this);
        return attrOrNull(__native.getAttribute(id, attrName)) || '';
      },
      set(value) {
        const id = nodeIdOf(this);
        __native.setAttribute(id, attrName, asString(value));
      },
    });
  }

  function reflectBool(proto, prop, attr) {
    const attrName = attr === undefined ? prop.toLowerCase() : attr;
    Object.defineProperty(proto, prop, {
      configurable: true,
      enumerable: true,
      get() {
        const id = nodeIdOf(this);
        return !!__native.hasAttribute(id, attrName);
      },
      set(value) {
        const id = nodeIdOf(this);
        if (value) __native.setAttribute(id, attrName, '');
        else __native.removeAttribute(id, attrName);
      },
    });
  }

  function reflectNumber(proto, prop, attr) {
    const attrName = attr === undefined ? prop.toLowerCase() : attr;
    Object.defineProperty(proto, prop, {
      configurable: true,
      enumerable: true,
      get() {
        const id = nodeIdOf(this);
        const raw = __native.getAttribute(id, attrName);
        const n = Number(raw);
        return isFinite(n) ? n : 0;
      },
      set(value) {
        const id = nodeIdOf(this);
        const n = Number(value);
        __native.setAttribute(id, attrName, isFinite(n) ? String(n) : '0');
      },
    });
  }

  function reflectUrl(proto, prop, attr) {
    const attrName = attr === undefined ? prop.toLowerCase() : attr;
    Object.defineProperty(proto, prop, {
      configurable: true,
      enumerable: true,
      get() {
        const id = nodeIdOf(this);
        const raw = attrOrNull(__native.getAttribute(id, attrName));
        if (raw === null || raw === '') return '';
        try {
          return new URL(raw, documentObj.URL).href;
        } catch (_e) {
          return raw;
        }
      },
      set(value) {
        const id = nodeIdOf(this);
        __native.setAttribute(id, attrName, asString(value));
      },
    });
  }

  [
    'type', 'rel', 'alt', 'title', 'name', 'placeholder', 'media', 'target',
    'download', 'integrity', 'charset', 'content', 'lang', 'dir', 'role',
    'slot', 'srcset', 'method', 'enctype', 'accept', 'autocomplete', 'pattern',
    'min', 'max', 'step', 'inputMode', 'enterKeyHint', 'as', 'sizes',
    'referrerPolicy', 'loading', 'decoding', 'crossOrigin', 'htmlFor',
  ].forEach(function (prop) {
    let attr = prop.toLowerCase();
    if (prop === 'htmlFor') attr = 'for';
    if (prop === 'inputMode') attr = 'inputmode';
    if (prop === 'enterKeyHint') attr = 'enterkeyhint';
    if (prop === 'referrerPolicy') attr = 'referrerpolicy';
    if (prop === 'crossOrigin') attr = 'crossorigin';
    reflectString(HTMLElement.prototype, prop, attr);
  });
  reflectUrl(HTMLElement.prototype, 'href', 'href');
  reflectUrl(HTMLElement.prototype, 'src', 'src');
  reflectUrl(HTMLElement.prototype, 'action', 'action');
  reflectUrl(HTMLElement.prototype, 'poster', 'poster');
  [
    'disabled', 'hidden', 'async', 'defer', 'multiple', 'selected', 'required',
    'readOnly', 'autofocus', 'controls', 'autoplay', 'loop', 'muted', 'open',
    'noValidate', 'formNoValidate', 'default', 'itemScope',
  ].forEach(function (prop) {
    let attr = prop.toLowerCase();
    if (prop === 'noModule') attr = 'nomodule';
    if (prop === 'readOnly') attr = 'readonly';
    if (prop === 'noValidate') attr = 'novalidate';
    if (prop === 'formNoValidate') attr = 'formnovalidate';
    if (prop === 'itemScope') attr = 'itemscope';
    reflectBool(HTMLElement.prototype, prop, attr);
  });
  reflectBool(HTMLElement.prototype, 'noModule', 'nomodule');
  [
    'width', 'height', 'tabIndex', 'cols', 'rows', 'size', 'maxLength',
    'minLength', 'colSpan', 'rowSpan', 'start',
  ].forEach(function (prop) {
    let attr = prop.toLowerCase();
    if (prop === 'tabIndex') attr = 'tabindex';
    if (prop === 'maxLength') attr = 'maxlength';
    if (prop === 'minLength') attr = 'minlength';
    if (prop === 'colSpan') attr = 'colspan';
    if (prop === 'rowSpan') attr = 'rowspan';
    reflectNumber(HTMLElement.prototype, prop, attr);
  });
  Object.defineProperty(HTMLElement.prototype, 'naturalWidth', {
    configurable: true, enumerable: true,
    get() { return 0; },
  });
  Object.defineProperty(HTMLElement.prototype, 'naturalHeight', {
    configurable: true, enumerable: true,
    get() { return 0; },
  });
  Object.defineProperty(HTMLElement.prototype, 'complete', {
    configurable: true, enumerable: true,
    get() {
      const id = nodeIdOf(this);
      return !__native.hasAttribute(id, 'src');
    },
  });

  function DocumentFragment() {
    if (!(this instanceof DocumentFragment)) {
      throw new TypeError("Failed to construct 'DocumentFragment': Please use the 'new' operator.");
    }
    defineHidden(this, '__fragment', true, false);
    defineHidden(this, '__children', [], true);
  }
  DocumentFragment.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(DocumentFragment.prototype, 'constructor', {
    value: DocumentFragment, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(DocumentFragment.prototype, Object.getOwnPropertyDescriptors({
    get nodeType() { return 11; },
    get nodeName() { return '#document-fragment'; },
    get tagName() { return null; },
    get localName() { return null; },
    get namespaceURI() { return null; },
    get nodeValue() { return null; },
    set nodeValue(_v) {},
    get id() { return ''; },
    set id(_v) {},
    get className() { return ''; },
    set className(_v) {},
    get parentNode() { return null; },
    get parentElement() { return null; },
    get nextSibling() { return null; },
    get previousSibling() { return null; },
    get nextElementSibling() { return null; },
    get previousElementSibling() { return null; },
    get ownerDocument() { return documentObj; },
    get isConnected() { return false; },
    get childNodes() { return this.__children.slice(); },
    get children() {
      return this.__children.filter(function (n) { return n.nodeType === 1; });
    },
    get childElementCount() { return this.children.length; },
    get firstChild() { return this.__children.length > 0 ? this.__children[0] : null; },
    get lastChild() {
      return this.__children.length > 0 ? this.__children[this.__children.length - 1] : null;
    },
    get firstElementChild() {
      for (let i = 0; i < this.__children.length; i++) {
        if (this.__children[i].nodeType === 1) return this.__children[i];
      }
      return null;
    },
    get lastElementChild() {
      for (let i = this.__children.length - 1; i >= 0; i--) {
        if (this.__children[i].nodeType === 1) return this.__children[i];
      }
      return null;
    },
    get textContent() {
      let out = '';
      for (let i = 0; i < this.__children.length; i++) {
        const t = this.__children[i].textContent;
        if (t !== null && t !== undefined) out += String(t);
      }
      return out;
    },
    set textContent(value) {
      for (let i = 0; i < this.__children.length; i++) fragmentOf.delete(this.__children[i]);
      this.__children.length = 0;
      const text = asString(value);
      if (text !== '') this.appendChild(documentObj.createTextNode(text));
    },
    get innerHTML() {
      const temp = documentObj.createElement('div');
      for (let i = 0; i < this.__children.length; i++) {
        temp.appendChild(this.__children[i].cloneNode(true));
      }
      return temp.innerHTML;
    },
    set innerHTML(value) {
      for (let i = 0; i < this.__children.length; i++) fragmentOf.delete(this.__children[i]);
      this.__children.length = 0;
      const temp = documentObj.createElement('div');
      temp.innerHTML = asString(value);
      const kids = temp.childNodes.slice();
      for (let i = 0; i < kids.length; i++) this.appendChild(kids[i]);
    },
    appendChild(child) {
      if (isFragment(child)) {
        const items = child.__children.slice();
        for (let i = 0; i < items.length; i++) fragmentOf.delete(items[i]);
        child.__children.length = 0;
        for (let i = 0; i < items.length; i++) this.appendChild(items[i]);
        return child;
      }
      unwrapNode(child);
      detachWrapper(child);
      this.__children.push(child);
      fragmentOf.set(child, this);
      return child;
    },
    insertBefore(child, reference) {
      if (reference === undefined || reference === null) return this.appendChild(child);
      if (isFragment(child)) {
        const items = child.__children.slice();
        for (let i = 0; i < items.length; i++) fragmentOf.delete(items[i]);
        child.__children.length = 0;
        for (let i = 0; i < items.length; i++) this.insertBefore(items[i], reference);
        return child;
      }
      unwrapNode(child);
      const idx = this.__children.indexOf(reference);
      if (idx < 0) return this.appendChild(child);
      detachWrapper(child);
      this.__children.splice(idx, 0, child);
      fragmentOf.set(child, this);
      return child;
    },
    removeChild(child) {
      const idx = this.__children.indexOf(child);
      if (idx < 0) return null;
      this.__children.splice(idx, 1);
      fragmentOf.delete(child);
      return child;
    },
    replaceChild(newChild, oldChild) {
      this.insertBefore(newChild, oldChild);
      this.removeChild(oldChild);
      return oldChild;
    },
    append(...items) {
      for (let i = 0; i < items.length; i++) this.appendChild(toNode(items[i]));
    },
    prepend(...items) {
      const ref = this.firstChild;
      for (let i = 0; i < items.length; i++) this.insertBefore(toNode(items[i]), ref);
    },
    replaceChildren(...items) {
      for (let i = 0; i < this.__children.length; i++) fragmentOf.delete(this.__children[i]);
      this.__children.length = 0;
      for (let i = 0; i < items.length; i++) this.appendChild(toNode(items[i]));
    },
    remove() {},
    contains(other) {
      if (other === null || other === undefined) return false;
      let cur = other;
      let guard = 0;
      while (cur && guard++ < 200000) {
        if (cur === this) return true;
        cur = cur.parentNode;
      }
      return false;
    },
    getRootNode() { return this; },
    cloneNode(deep) {
      const clone = new DocumentFragment();
      if (deep) {
        for (let i = 0; i < this.__children.length; i++) {
          clone.appendChild(this.__children[i].cloneNode(true));
        }
      }
      return clone;
    },
    querySelector(selector) {
      const all = this.querySelectorAll(selector);
      return all.length > 0 ? all[0] : null;
    },
    querySelectorAll(selector) {
      if (selector === undefined || selector === null) return [];
      const roots = [];
      for (let i = 0; i < this.__children.length; i++) roots.push(unwrapNode(this.__children[i]));
      return querySelectorAllFromIds(roots, String(selector));
    },
    getElementsByTagName(tag) {
      const want = String(tag).trim().toLowerCase();
      const roots = [];
      for (let i = 0; i < this.__children.length; i++) roots.push(unwrapNode(this.__children[i]));
      const out = [];
      const stack = roots.slice().reverse();
      let guard = 0;
      while (stack.length > 0 && guard++ < 200000) {
        const cur = stack.pop();
        if (__native.isElement(cur)) {
          const actual = __native.tagName(cur);
          if (want === '*' || (actual !== null && actual !== undefined && String(actual).toLowerCase() === want)) {
            out.push(wrapNode(cur));
          }
          const kids = __native.childNodes(cur);
          for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
        }
      }
      return out;
    },
    getElementsByClassName(cls) {
      const want = String(cls).trim().split(/\s+/).filter(Boolean);
      if (want.length === 0) return [];
      const roots = [];
      for (let i = 0; i < this.__children.length; i++) roots.push(unwrapNode(this.__children[i]));
      const out = [];
      const stack = roots.slice().reverse();
      let guard = 0;
      while (stack.length > 0 && guard++ < 200000) {
        const cur = stack.pop();
        if (__native.isElement(cur)) {
          const raw = __native.getClassList(cur);
          const classes = raw === undefined || raw === null ? [] : String(raw).split(/\s+/);
          let all = true;
          for (let i = 0; i < want.length; i++) {
            if (classes.indexOf(want[i]) < 0) { all = false; break; }
          }
          if (all) out.push(wrapNode(cur));
          const kids = __native.childNodes(cur);
          for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
        }
      }
      return out;
    },
    addEventListener(type, callback, options) {
      addListener(this, String(type), callback, options);
    },
    removeEventListener(type, callback, options) {
      removeListener(this, String(type), callback, options);
    },
    dispatchEvent(event) {
      return !dispatchEventObject(this, event);
    },
  }));

  function Image(width, height) {
    const img = documentObj.createElement('img');
    if (width !== undefined) img.setAttribute('width', String(width));
    if (height !== undefined) img.setAttribute('height', String(height));
    return img;
  }
  Image.prototype = HTMLImageElement.prototype;
  Object.setPrototypeOf(Image, HTMLImageElement);
  Object.defineProperty(HTMLImageElement.prototype, 'constructor', {
    value: HTMLImageElement, writable: true, enumerable: false, configurable: true,
  });

  // -------------------------------------------------------------------
  // document
  // -------------------------------------------------------------------

  const fontFaceSet = Object.create(EventTarget.prototype);
  fontFaceSet.status = 'loaded';
  fontFaceSet.size = 0;
  fontFaceSet.check = function () { return true; };
  fontFaceSet.load = function () { return Promise.resolve([]); };
  fontFaceSet.add = function (face) { return face; };
  fontFaceSet.delete = function () { return false; };
  fontFaceSet.clear = function () {};
  fontFaceSet.forEach = function () {};
  fontFaceSet.ready = Promise.resolve(fontFaceSet);

  const implementationObj = {
    hasFeature: function () { return true; },
    createDocumentType: function (name, publicId, systemId) {
      return {
        name: String(name === undefined ? '' : name),
        publicId: String(publicId === undefined ? '' : publicId),
        systemId: String(systemId === undefined ? '' : systemId),
        nodeType: 10,
        nodeName: String(name === undefined ? '' : name),
      };
    },
  };

  function viewportRectsFromFlat(raw) {
    const sx = Number(__native.scrollX()) || 0;
    const sy = Number(__native.scrollY()) || 0;
    const out = [];
    for (let i = 0; i + 3 < raw.length; i += 4) {
      out.push(new DOMRect(
        Number(raw[i]) - sx,
        Number(raw[i + 1]) - sy,
        Number(raw[i + 2]),
        Number(raw[i + 3])
      ));
    }
    Object.defineProperty(out, 'item', {
      value: function (index) {
        const n = Number(index);
        return n >= 0 && n < out.length ? out[n] : null;
      },
      enumerable: false, configurable: true, writable: true,
    });
    return out;
  }

  function nodeViewportRects(node) {
    if (!node || typeof node !== 'object' || typeof node.__nodeId !== 'number') return [];
    if (typeof node.getClientRects === 'function') return node.getClientRects();
    return viewportRectsFromFlat(__native.nodeRects(node.__nodeId));
  }

  function Range() {
    throw new TypeError('Illegal constructor');
  }
  Range.prototype = Object.create(Object.prototype);
  Object.defineProperty(Range.prototype, 'constructor', {
    value: Range, writable: true, enumerable: false, configurable: true,
  });

  function createRangeInternal() {
    const range = Object.create(Range.prototype);
    defineHidden(range, '_startContainer', documentObj, true);
    defineHidden(range, '_startOffset', 0, true);
    defineHidden(range, '_endContainer', documentObj, true);
    defineHidden(range, '_endOffset', 0, true);
    return range;
  }

  function rangeNodeLength(node) {
    if (!node) return 0;
    if (node.nodeType === 3) return (node.textContent || '').length;
    return node.childNodes.length;
  }

  function rangeCommonAncestor(a, b) {
    const ancestors = [];
    let cur = a;
    let guard = 0;
    while (cur && guard++ < 200000) {
      ancestors.push(cur);
      cur = cur.parentNode;
    }
    cur = b;
    guard = 0;
    while (cur && guard++ < 200000) {
      if (ancestors.indexOf(cur) >= 0) return cur;
      cur = cur.parentNode;
    }
    return documentObj;
  }

  function rangePositionAfter(aContainer, aOffset, bContainer, bOffset) {
    if (aContainer === bContainer) return aOffset > bOffset;
    const common = rangeCommonAncestor(aContainer, bContainer);
    if (!common) return false;
    const children = common.childNodes;
    const aRoot = aContainer === common ? aContainer : (function () {
      let cur = aContainer;
      while (cur && cur.parentNode && cur.parentNode !== common) cur = cur.parentNode;
      return cur;
    })();
    const bRoot = bContainer === common ? bContainer : (function () {
      let cur = bContainer;
      while (cur && cur.parentNode && cur.parentNode !== common) cur = cur.parentNode;
      return cur;
    })();
    if (aContainer === common) return aOffset > children.indexOf(bRoot);
    if (bContainer === common) return children.indexOf(aRoot) >= bOffset;
    return children.indexOf(aRoot) > children.indexOf(bRoot);
  }

  Object.defineProperties(Range.prototype, {
    startContainer: { configurable: true, enumerable: true, get: function () { return this._startContainer; } },
    endContainer: { configurable: true, enumerable: true, get: function () { return this._endContainer; } },
    startOffset: { configurable: true, enumerable: true, get: function () { return this._startOffset; } },
    endOffset: { configurable: true, enumerable: true, get: function () { return this._endOffset; } },
    collapsed: {
      configurable: true, enumerable: true,
      get: function () {
        return this._startContainer === this._endContainer && this._startOffset === this._endOffset;
      },
    },
    commonAncestorContainer: {
      configurable: true, enumerable: true,
      get: function () {
        return rangeCommonAncestor(this._startContainer, this._endContainer);
      },
    },
  });

  Range.prototype.setStart = function (node, offset) {
    if (!node || typeof node !== 'object') throw new TypeError('Range.setStart requires a Node');
    let value = Math.floor(Number(offset) || 0);
    const max = rangeNodeLength(node);
    if (value < 0 || value > max) throw new DOMException('Offset is out of range.', 'IndexSizeError');
    if (value < 0) value = 0;
    this._startContainer = node;
    this._startOffset = value;
    if (rangePositionAfter(this._startContainer, this._startOffset, this._endContainer, this._endOffset)) {
      this._endContainer = this._startContainer;
      this._endOffset = this._startOffset;
    }
  };
  Range.prototype.setEnd = function (node, offset) {
    if (!node || typeof node !== 'object') throw new TypeError('Range.setEnd requires a Node');
    let value = Math.floor(Number(offset) || 0);
    const max = rangeNodeLength(node);
    if (value < 0 || value > max) throw new DOMException('Offset is out of range.', 'IndexSizeError');
    this._endContainer = node;
    this._endOffset = value;
    if (rangePositionAfter(this._startContainer, this._startOffset, this._endContainer, this._endOffset)) {
      this._startContainer = this._endContainer;
      this._startOffset = this._endOffset;
    }
  };
  Range.prototype.setStartBefore = function (node) {
    const parent = node && node.parentNode;
    if (!parent) throw new DOMException('The node has no parent.', 'InvalidNodeTypeError');
    this.setStart(parent, parent.childNodes.indexOf(node));
  };
  Range.prototype.setStartAfter = function (node) {
    const parent = node && node.parentNode;
    if (!parent) throw new DOMException('The node has no parent.', 'InvalidNodeTypeError');
    this.setStart(parent, parent.childNodes.indexOf(node) + 1);
  };
  Range.prototype.setEndBefore = function (node) {
    const parent = node && node.parentNode;
    if (!parent) throw new DOMException('The node has no parent.', 'InvalidNodeTypeError');
    this.setEnd(parent, parent.childNodes.indexOf(node));
  };
  Range.prototype.setEndAfter = function (node) {
    const parent = node && node.parentNode;
    if (!parent) throw new DOMException('The node has no parent.', 'InvalidNodeTypeError');
    this.setEnd(parent, parent.childNodes.indexOf(node) + 1);
  };
  Range.prototype.selectNode = function (node) {
    if (!node || typeof node !== 'object') throw new TypeError('Range.selectNode requires a Node');
    const parent = node.parentNode;
    if (!parent) {
      this._startContainer = node;
      this._startOffset = 0;
      this._endContainer = node;
      this._endOffset = rangeNodeLength(node);
      return;
    }
    const index = parent.childNodes.indexOf(node);
    this._startContainer = parent;
    this._startOffset = index < 0 ? 0 : index;
    this._endContainer = parent;
    this._endOffset = this._startOffset + 1;
  };
  Range.prototype.selectNodeContents = function (node) {
    if (!node || typeof node !== 'object') throw new TypeError('Range.selectNodeContents requires a Node');
    this._startContainer = node;
    this._startOffset = 0;
    this._endContainer = node;
    this._endOffset = rangeNodeLength(node);
  };
  Range.prototype.collapse = function (toStart) {
    if (toStart) {
      this._endContainer = this._startContainer;
      this._endOffset = this._startOffset;
    } else {
      this._startContainer = this._endContainer;
      this._startOffset = this._endOffset;
    }
  };
  Range.prototype.cloneRange = function () {
    const copy = createRangeInternal();
    copy._startContainer = this._startContainer;
    copy._startOffset = this._startOffset;
    copy._endContainer = this._endContainer;
    copy._endOffset = this._endOffset;
    return copy;
  };
  Range.prototype.detach = function () {};
  Range.prototype.compareBoundaryPoints = function (how, sourceRange) {
    if (!sourceRange || typeof sourceRange !== 'object') {
      throw new TypeError('compareBoundaryPoints requires a Range');
    }
    let aContainer;
    let aOffset;
    let bContainer;
    let bOffset;
    switch (Number(how)) {
      case 0: aContainer = this._startContainer; aOffset = this._startOffset; bContainer = sourceRange._startContainer; bOffset = sourceRange._startOffset; break;
      case 1: aContainer = this._startContainer; aOffset = this._startOffset; bContainer = sourceRange._endContainer; bOffset = sourceRange._endOffset; break;
      case 2: aContainer = this._endContainer; aOffset = this._endOffset; bContainer = sourceRange._startContainer; bOffset = sourceRange._startOffset; break;
      case 3: aContainer = this._endContainer; aOffset = this._endOffset; bContainer = sourceRange._endContainer; bOffset = sourceRange._endOffset; break;
      default: throw new DOMException('Invalid compareBoundaryPoints mode.', 'NotSupportedError');
    }
    if (aContainer === bContainer) return aOffset < bOffset ? -1 : (aOffset > bOffset ? 1 : 0);
    return rangePositionAfter(aContainer, aOffset, bContainer, bOffset) ? 1 : -1;
  };
  Range.prototype.toString = function () {
    if (this.collapsed) return '';
    if (this._startContainer === this._endContainer && this._startContainer.nodeType === 3) {
      const text = String(this._startContainer.textContent || '');
      return text.slice(this._startOffset, this._endOffset);
    }
    const common = this.commonAncestorContainer;
    return common && common.textContent ? String(common.textContent) : '';
  };
  Range.prototype.getClientRects = function () {
    if (this.collapsed) {
      const empty = [];
      Object.defineProperty(empty, 'item', { value: function () { return null; }, enumerable: false, configurable: true, writable: true });
      return empty;
    }
    const out = [];
    const startRects = nodeViewportRects(this._startContainer);
    const endRects = this._endContainer === this._startContainer ? [] : nodeViewportRects(this._endContainer);
    for (let i = 0; i < startRects.length; i++) out.push(startRects[i]);
    for (let i = 0; i < endRects.length; i++) out.push(endRects[i]);
    if (out.length === 0) {
      const common = this.commonAncestorContainer;
      const fallback = nodeViewportRects(common);
      for (let i = 0; i < fallback.length; i++) out.push(fallback[i]);
    }
    Object.defineProperty(out, 'item', {
      value: function (index) {
        const n = Number(index);
        return n >= 0 && n < out.length ? out[n] : null;
      },
      enumerable: false, configurable: true, writable: true,
    });
    return out;
  };
  Range.prototype.getBoundingClientRect = function () {
    const rects = this.getClientRects();
    if (rects.length === 0) return new DOMRect(0, 0, 0, 0);
    let left = rects[0].left;
    let top = rects[0].top;
    let right = rects[0].right;
    let bottom = rects[0].bottom;
    for (let i = 1; i < rects.length; i++) {
      if (rects[i].left < left) left = rects[i].left;
      if (rects[i].top < top) top = rects[i].top;
      if (rects[i].right > right) right = rects[i].right;
      if (rects[i].bottom > bottom) bottom = rects[i].bottom;
    }
    return new DOMRect(left, top, right - left, bottom - top);
  };
  Range.prototype.deleteContents = function () {
    if (this.collapsed) return;
    if (this._startContainer === this._endContainer && this._startContainer.nodeType === 3) {
      const text = String(this._startContainer.textContent || '');
      this._startContainer.textContent = text.slice(0, this._startOffset) + text.slice(this._endOffset);
      this._endOffset = this._startOffset;
      return;
    }
    if (this._startContainer === this._endContainer && this._startContainer.nodeType === 1) {
      const kids = this._startContainer.childNodes;
      for (let i = Math.min(this._endOffset, kids.length) - 1; i >= this._startOffset; i--) {
        if (kids[i]) this._startContainer.removeChild(kids[i]);
      }
      this._endOffset = this._startOffset;
    }
  };
  Range.prototype.insertNode = function (node) {
    if (!node || typeof node !== 'object') throw new TypeError('Range.insertNode requires a Node');
    const container = this._startContainer;
    if (container.nodeType === 1) {
      const ref = container.childNodes[this._startOffset] || null;
      container.insertBefore(node, ref);
    } else if (container.nodeType === 3 && container.parentNode) {
      const parent = container.parentNode;
      const ref = container.nextSibling;
      parent.insertBefore(node, ref);
    }
  };

  function Selection() {
    throw new TypeError('Illegal constructor');
  }
  Selection.prototype = Object.create(Object.prototype);
  Object.defineProperty(Selection.prototype, 'constructor', {
    value: Selection, writable: true, enumerable: false, configurable: true,
  });
  function createSelectionInternal() {
    const sel = Object.create(Selection.prototype);
    defineHidden(sel, '_ranges', [], true);
    return sel;
  }
  let selectionSingleton = null;
  function getSelectionInternal() {
    if (!selectionSingleton) selectionSingleton = createSelectionInternal();
    return selectionSingleton;
  }
  Object.defineProperties(Selection.prototype, {
    rangeCount: { configurable: true, enumerable: true, get: function () { return this._ranges.length; } },
    isCollapsed: { configurable: true, enumerable: true, get: function () { return this._ranges.length === 0 || this._ranges[0].collapsed; } },
    anchorNode: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].startContainer : null; } },
    anchorOffset: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].startOffset : 0; } },
    focusNode: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].endContainer : null; } },
    focusOffset: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].endOffset : 0; } },
    type: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? 'Range' : 'None'; } },
  });
  Selection.prototype.getRangeAt = function (index) {
    const i = Number(index) | 0;
    if (i < 0 || i >= this._ranges.length) throw new DOMException('Index out of range.', 'IndexSizeError');
    return this._ranges[i];
  };
  Selection.prototype.addRange = function (range) {
    if (!range || !(range instanceof Range)) throw new TypeError('Selection.addRange requires a Range');
    if (this._ranges.length === 0) this._ranges.push(range);
  };
  Selection.prototype.removeRange = function (range) {
    const i = this._ranges.indexOf(range);
    if (i >= 0) this._ranges.splice(i, 1);
  };
  Selection.prototype.removeAllRanges = function () {
    this._ranges.length = 0;
  };
  Selection.prototype.empty = function () {
    this._ranges.length = 0;
  };
  Selection.prototype.collapse = function (node, offset) {
    const range = createRangeInternal();
    range.setStart(node, offset);
    range.collapse(true);
    this._ranges.length = 0;
    this._ranges.push(range);
  };
  Selection.prototype.collapseToStart = function () {
    if (this._ranges.length) this._ranges[0].collapse(true);
  };
  Selection.prototype.collapseToEnd = function () {
    if (this._ranges.length) this._ranges[0].collapse(false);
  };
  Selection.prototype.selectAllChildren = function (node) {
    const range = createRangeInternal();
    range.selectNodeContents(node);
    this._ranges.length = 0;
    this._ranges.push(range);
  };
  Selection.prototype.setBaseAndExtent = function (anchorNode, anchorOffset, focusNode, focusOffset) {
    const range = createRangeInternal();
    range.setStart(anchorNode, anchorOffset);
    range.setEnd(focusNode, focusOffset);
    this._ranges.length = 0;
    this._ranges.push(range);
  };
  Selection.prototype.extend = function (node, offset) {
    if (!this._ranges.length) this.collapse(node, offset);
    else this._ranges[0].setEnd(node, offset);
  };
  Selection.prototype.toString = function () {
    return this._ranges.length ? this._ranges[0].toString() : '';
  };

  const documentObj = {
    createRange() {
      return createRangeInternal();
    },
    getSelection() {
      return getSelectionInternal();
    },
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
    createElementNS(namespace, tag) {
      const ns = namespace === undefined || namespace === null ? '' : String(namespace);
      return wrapNode(__native.createElementNS(String(tag), ns));
    },
    createTextNode(text) {
      return wrapNode(__native.createTextNode(asString(text)));
    },
    createDocumentFragment() {
      return new DocumentFragment();
    },
    createEvent(interfaceName) {
      const name = String(interfaceName === undefined ? '' : interfaceName).toLowerCase();
      if (name === 'event' || name === 'events' || name === 'htmlevents') return new Event('');
      if (name === 'customevent') return new CustomEvent('');
      if (name === 'mouseevent' || name === 'mouseevents') return new MouseEvent('');
      if (name === 'keyboardevent' || name === 'keyevents') return new KeyboardEvent('');
      if (name === 'uievent' || name === 'uievents') return new UIEvent('');
      if (name === 'messageevent') return new MessageEvent('');
      if (name === 'errorevent') return new ErrorEvent('');
      throw new DOMException("The provided event type ('" + interfaceName + "') is invalid.", 'NotSupportedError');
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
        const kids = __native.childNodes(DOCUMENT_TARGET);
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
      return found >= 0 ? wrapNode(found) : documentObj.body;
    },
    get location() {
      return locationObj;
    },
    get URL() {
      return __native.currentUrl();
    },
    get documentURI() {
      return __native.currentUrl();
    },
    get referrer() {
      return '';
    },
    get defaultView() {
      return windowObj;
    },
    get readyState() {
      return readyState;
    },
    get cookie() {
      return String(__native.getCookie() || '');
    },
    set cookie(value) {
      __native.setCookie(asString(value));
    },
    get scripts() {
      return documentObj.getElementsByTagName('script');
    },
    get forms() {
      return documentObj.getElementsByTagName('form');
    },
    get images() {
      return documentObj.getElementsByTagName('img');
    },
    get links() {
      return documentObj.querySelectorAll('a[href], area[href]');
    },
    get compatMode() {
      return 'CSS1Compat';
    },
    get characterSet() {
      return 'UTF-8';
    },
    get charset() {
      return 'UTF-8';
    },
    get contentType() {
      return 'text/html';
    },
    get visibilityState() {
      return 'visible';
    },
    get hidden() {
      return false;
    },
    get implementation() {
      return implementationObj;
    },
    get fonts() {
      return fontFaceSet;
    },
    hasFocus() {
      return true;
    },
    addEventListener(type, callback, options) {
      addListener(DOCUMENT_TARGET, String(type), callback, options);
    },
    removeEventListener(type, callback, options) {
      removeListener(DOCUMENT_TARGET, String(type), callback, options);
    },
  };
  Object.setPrototypeOf(documentObj, Document.prototype);
  defineHidden(documentObj, '__nodeId', DOCUMENT_TARGET, false);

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
      key(index) {
        const keys = backend.keys();
        const i = Number(index) || 0;
        return i >= 0 && i < keys.length ? keys[i] : null;
      },
      get length() {
        return backend.keys().length;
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
    keys() {
      return __native.storageKeys();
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
    keys() {
      return Array.from(memoryStorage.keys());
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
    trace(...args) { consoleWrite('debug', args); },
    dir(value) { consoleWrite('log', [value]); },
    assert(condition, ...args) {
      if (!condition) consoleWrite('error', ['Assertion failed:', ...args]);
    },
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

  function requestIdleCallbackFn(callback, options) {
    if (typeof callback !== 'function') throw new TypeError('requestIdleCallback requires a function');
    const start = lastNow;
    const id = nextTimerId++;
    timers.set(id, {
      kind: 'idle',
      callback: function () {
        callback.call(null, {
          didTimeout: false,
          timeRemaining: function () { return Math.max(0, 50 - (lastNow - start)); },
        });
      },
      args: [],
      due: lastNow + 1,
      interval: 0,
      passTime: false,
    });
    return id;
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
  windowObj.__browser_run_timers = runTimersInternal;

  // -------------------------------------------------------------------
  // performance
  // -------------------------------------------------------------------

  const perfTimeOriginMono = nowMono();
  const perfTimeOriginWall = Date.now() - perfTimeOriginMono;
  const perfEntries = [];

  perfTiming = {
    navigationStart: perfTimeOriginWall,
    unloadEventStart: 0,
    unloadEventEnd: 0,
    redirectStart: 0,
    redirectEnd: 0,
    fetchStart: perfTimeOriginWall,
    domainLookupStart: perfTimeOriginWall,
    domainLookupEnd: perfTimeOriginWall,
    connectStart: perfTimeOriginWall,
    connectEnd: perfTimeOriginWall,
    secureConnectionStart: 0,
    requestStart: perfTimeOriginWall,
    responseStart: perfTimeOriginWall,
    responseEnd: perfTimeOriginWall + 1,
    domLoading: perfTimeOriginWall + 1,
    domInteractive: 0,
    domContentLoadedEventStart: 0,
    domContentLoadedEventEnd: 0,
    domComplete: 0,
    loadEventStart: 0,
    loadEventEnd: 0,
  };

  function findPerformanceMark(name) {
    for (let i = perfEntries.length - 1; i >= 0; i--) {
      if (perfEntries[i].entryType === 'mark' && perfEntries[i].name === name) {
        return perfEntries[i];
      }
    }
    return null;
  }

  function performanceEntryObject(entry) {
    return {
      name: entry.name,
      entryType: entry.entryType,
      startTime: entry.startTime,
      duration: entry.duration,
      detail: entry.detail === undefined ? null : entry.detail,
      toJSON: function () {
        return {
          name: this.name,
          entryType: this.entryType,
          startTime: this.startTime,
          duration: this.duration,
        };
      },
    };
  }

  const performanceObj = {
    timeOrigin: perfTimeOriginWall,
    timing: perfTiming,
    navigation: { type: 0, redirectCount: 0 },
    now() {
      return Math.max(0, nowMono() - perfTimeOriginMono);
    },
    mark(name, options) {
      const entry = {
        name: String(name),
        entryType: 'mark',
        startTime: performanceObj.now(),
        duration: 0,
        detail: options && typeof options === 'object' && options.detail !== undefined ? options.detail : null,
      };
      perfEntries.push(entry);
      return performanceEntryObject(entry);
    },
    measure(name, startOrOptions, endMark) {
      let startTime = 0;
      let endTime = performanceObj.now();
      let detail = null;
      const resolve = function (value, what) {
        if (typeof value === 'number') return value;
        const mark = findPerformanceMark(String(value));
        if (!mark) {
          throw new DOMException("The mark '" + String(value) + "' has not been created.", 'SyntaxError');
        }
        return mark.startTime;
      };
      if (startOrOptions && typeof startOrOptions === 'object') {
        if (startOrOptions.detail !== undefined) detail = startOrOptions.detail;
        if (startOrOptions.start !== undefined) startTime = resolve(startOrOptions.start, 'start');
        if (startOrOptions.end !== undefined) endTime = resolve(startOrOptions.end, 'end');
      } else if (startOrOptions !== undefined) {
        startTime = resolve(startOrOptions, 'start');
      }
      if (endMark !== undefined) endTime = resolve(endMark, 'end');
      const entry = {
        name: String(name),
        entryType: 'measure',
        startTime: startTime,
        duration: Math.max(0, endTime - startTime),
        detail: detail,
      };
      perfEntries.push(entry);
      return performanceEntryObject(entry);
    },
    getEntries() {
      return perfEntries.map(performanceEntryObject);
    },
    getEntriesByName(name, type) {
      const want = String(name);
      const out = [];
      for (let i = 0; i < perfEntries.length; i++) {
        const e = perfEntries[i];
        if (e.name === want && (type === undefined || e.entryType === String(type))) {
          out.push(performanceEntryObject(e));
        }
      }
      return out;
    },
    getEntriesByType(type) {
      const want = String(type);
      const out = [];
      for (let i = 0; i < perfEntries.length; i++) {
        if (perfEntries[i].entryType === want) out.push(performanceEntryObject(perfEntries[i]));
      }
      return out;
    },
    clearMarks(name) {
      for (let i = perfEntries.length - 1; i >= 0; i--) {
        if (perfEntries[i].entryType === 'mark' && (name === undefined || perfEntries[i].name === String(name))) {
          perfEntries.splice(i, 1);
        }
      }
    },
    clearMeasures(name) {
      for (let i = perfEntries.length - 1; i >= 0; i--) {
        if (perfEntries[i].entryType === 'measure' && (name === undefined || perfEntries[i].name === String(name))) {
          perfEntries.splice(i, 1);
        }
      }
    },
    clearResourceTimings() {},
    toJSON() {
      return { timeOrigin: perfTimeOriginWall, timing: perfTiming };
    },
  };

  // -------------------------------------------------------------------
  // URL / URLSearchParams
  // -------------------------------------------------------------------

  function nativeUrlParts(input, base) {
    const raw = __native.parseUrl(String(input), base === undefined || base === null ? null : String(base));
    if (raw === undefined || raw === null) return null;
    return {
      href: String(raw[0]),
      protocol: String(raw[1]),
      username: String(raw[2]),
      password: String(raw[3]),
      host: String(raw[4]),
      hostname: String(raw[5]),
      port: String(raw[6]),
      pathname: String(raw[7]),
      search: String(raw[8]),
      hash: String(raw[9]),
      origin: String(raw[10]),
    };
  }

  function urlEncodeComponent(value) {
    return encodeURIComponent(String(value))
      .replace(/[!'()~*]/g, function (c) {
        return '%' + c.charCodeAt(0).toString(16).toUpperCase();
      })
      .replace(/%20/g, '+');
  }

  function urlDecodeComponent(value) {
    const s = String(value).replace(/\+/g, ' ');
    try {
      return decodeURIComponent(s);
    } catch (_e) {
      return s;
    }
  }

  function parseQueryString(input) {
    const out = [];
    let s = String(input);
    if (s.charAt(0) === '?') s = s.slice(1);
    if (s === '') return out;
    const parts = s.split('&');
    for (let i = 0; i < parts.length; i++) {
      if (parts[i] === '') continue;
      const eq = parts[i].indexOf('=');
      if (eq < 0) out.push([urlDecodeComponent(parts[i]), '']);
      else out.push([urlDecodeComponent(parts[i].slice(0, eq)), urlDecodeComponent(parts[i].slice(eq + 1))]);
    }
    return out;
  }

  class URLSearchParams {
    constructor(init) {
      defineHidden(this, '_entries', [], true);
      defineHidden(this, '_url', null, true);
      if (init === undefined || init === null) return;
      if (init instanceof URLSearchParams) {
        for (let i = 0; i < init._entries.length; i++) {
          this._entries.push([init._entries[i][0], init._entries[i][1]]);
        }
      } else if (typeof init === 'string') {
        this._entries = parseQueryString(init);
      } else if (Array.isArray(init)) {
        for (let i = 0; i < init.length; i++) {
          const pair = init[i];
          if (pair && pair.length >= 2) this._entries.push([String(pair[0]), String(pair[1])]);
        }
      } else if (typeof init === 'object') {
        if (typeof init[Symbol.iterator] === 'function') {
          for (const pair of init) {
            if (pair && pair.length >= 2) this._entries.push([String(pair[0]), String(pair[1])]);
          }
        } else {
          const keys = Object.keys(init);
          for (let i = 0; i < keys.length; i++) {
            const value = init[keys[i]];
            if (Array.isArray(value)) {
              for (let j = 0; j < value.length; j++) this._entries.push([keys[i], String(value[j])]);
            } else {
              this._entries.push([keys[i], String(value)]);
            }
          }
        }
      }
    }
    _sync() {
      if (this._url) {
        const search = this.toString() === '' ? '' : '?' + this.toString();
        const next = Object.assign({}, this._url._parts);
        next.search = search;
        const parsed = nativeUrlParts(buildUrlString(next), null);
        if (parsed) this._url._parts = parsed;
      }
    }
    _resetFromString(str) {
      this._entries = parseQueryString(str);
    }
    append(name, value) {
      this._entries.push([String(name), String(value)]);
      this._sync();
    }
    delete(name) {
      const key = String(name);
      this._entries = this._entries.filter(function (pair) { return pair[0] !== key; });
      this._sync();
    }
    get(name) {
      const key = String(name);
      for (let i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === key) return this._entries[i][1];
      }
      return null;
    }
    getAll(name) {
      const key = String(name);
      const out = [];
      for (let i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === key) out.push(this._entries[i][1]);
      }
      return out;
    }
    has(name) {
      const key = String(name);
      for (let i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === key) return true;
      }
      return false;
    }
    set(name, value) {
      const key = String(name);
      const val = String(value);
      let found = false;
      const next = [];
      for (let i = 0; i < this._entries.length; i++) {
        const pair = this._entries[i];
        if (pair[0] === key) {
          if (!found) {
            next.push([key, val]);
            found = true;
          }
        } else {
          next.push(pair);
        }
      }
      if (!found) next.push([key, val]);
      this._entries = next;
      this._sync();
    }
    sort() {
      this._entries.sort(function (a, b) {
        return a[0] < b[0] ? -1 : a[0] > b[0] ? 1 : 0;
      });
      this._sync();
    }
    forEach(cb, thisArg) {
      for (let i = 0; i < this._entries.length; i++) {
        cb.call(thisArg, this._entries[i][1], this._entries[i][0], this);
      }
    }
    entries() {
      return this._entries.map(function (p) { return [p[0], p[1]]; })[Symbol.iterator]();
    }
    keys() {
      return this._entries.map(function (p) { return p[0]; })[Symbol.iterator]();
    }
    values() {
      return this._entries.map(function (p) { return p[1]; })[Symbol.iterator]();
    }
    [Symbol.iterator]() {
      return this.entries();
    }
    toString() {
      const parts = [];
      for (let i = 0; i < this._entries.length; i++) {
        parts.push(urlEncodeComponent(this._entries[i][0]) + '=' + urlEncodeComponent(this._entries[i][1]));
      }
      return parts.join('&');
    }
    get size() {
      return this._entries.length;
    }
  }

  function isSpecialScheme(protocol) {
    return protocol === 'http:' || protocol === 'https:' || protocol === 'ws:' ||
      protocol === 'wss:' || protocol === 'ftp:' || protocol === 'file:';
  }

  function buildUrlString(parts) {
    const special = isSpecialScheme(parts.protocol);
    if (!special && parts.host === '') {
      return parts.protocol + (parts.pathname || '') + parts.search + parts.hash;
    }
    let auth = '';
    if (parts.username || parts.password) {
      auth = parts.username + (parts.password ? ':' + parts.password : '') + '@';
    }
    return parts.protocol + '//' + auth + parts.host + (parts.pathname || '/') + parts.search + parts.hash;
  }

  function URL(input, base) {
    if (!(this instanceof URL)) {
      throw new TypeError("Failed to construct 'URL': Please use the 'new' operator.");
    }
    if (arguments.length < 1) {
      throw new TypeError("Failed to construct 'URL': 1 argument required, but only 0 present.");
    }
    const parsed = nativeUrlParts(input, base);
    if (!parsed) {
      throw new TypeError("Failed to construct 'URL': Invalid URL");
    }
    defineHidden(this, '_parts', parsed, true);
    defineHidden(this, '_searchParams', null, true);
  }

  function mutateUrl(url, mutator) {
    const next = Object.assign({}, url._parts);
    mutator(next);
    const href = buildUrlString(next);
    const parsed = nativeUrlParts(href, null);
    if (!parsed) throw new TypeError("Failed to execute URL setter: Invalid URL");
    url._parts = parsed;
    if (url._searchParams) url._searchParams._resetFromString(parsed.search);
  }

  [
    ['href', 'href'],
    ['protocol', 'protocol'],
    ['username', 'username'],
    ['password', 'password'],
    ['host', 'host'],
    ['hostname', 'hostname'],
    ['port', 'port'],
    ['pathname', 'pathname'],
    ['search', 'search'],
    ['hash', 'hash'],
    ['origin', 'origin'],
  ].forEach(function (pair) {
    const prop = pair[0];
    const field = pair[1];
    const readonly = prop === 'origin';
    const descriptor = {
      configurable: true,
      enumerable: true,
      get: function () {
        return this._parts[field];
      },
    };
    if (!readonly) {
      descriptor.set = function (value) {
        let v = String(value);
        if (prop === 'href') {
          const parsed = nativeUrlParts(v, null);
          if (!parsed) throw new TypeError("Failed to execute URL setter: Invalid URL");
          this._parts = parsed;
          if (this._searchParams) this._searchParams._resetFromString(parsed.search);
          return;
        }
        if (prop === 'protocol') {
          if (v && v.charAt(v.length - 1) !== ':') v += ':';
        } else if (prop === 'search') {
          if (v && v.charAt(0) !== '?') v = '?' + v;
          if (v === '?') v = '';
        } else if (prop === 'hash') {
          if (v && v.charAt(0) !== '#') v = '#' + v;
          if (v === '#') v = '';
        }
        mutateUrl(this, function (p) { p[field] = v; });
      };
    }
    Object.defineProperty(URL.prototype, prop, descriptor);
  });

  Object.defineProperty(URL.prototype, 'searchParams', {
    configurable: true,
    enumerable: true,
    get: function () {
      if (!this._searchParams) {
        const params = new URLSearchParams(this._parts.search);
        params._url = this;
        this._searchParams = params;
      }
      return this._searchParams;
    },
  });

  URL.prototype.toString = function () {
    return this._parts.href;
  };
  URL.prototype.toJSON = function () {
    return this._parts.href;
  };
  URL.canParse = function (input, base) {
    return !!nativeUrlParts(input, base);
  };
  URL.parse = function (input, base) {
    const parsed = nativeUrlParts(input, base);
    if (!parsed) return null;
    const url = Object.create(URL.prototype);
    defineHidden(url, '_parts', parsed, true);
    defineHidden(url, '_searchParams', null, true);
    return url;
  };

  // -------------------------------------------------------------------
  // TextEncoder / TextDecoder
  // -------------------------------------------------------------------

  function encodeUtf8Bytes(str) {
    const out = [];
    for (let i = 0; i < str.length; i++) {
      let cp = str.charCodeAt(i);
      if (cp >= 0xD800 && cp <= 0xDBFF) {
        if (i + 1 < str.length) {
          const low = str.charCodeAt(i + 1);
          if (low >= 0xDC00 && low <= 0xDFFF) {
            cp = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00);
            i++;
          } else {
            cp = 0xFFFD;
          }
        } else {
          cp = 0xFFFD;
        }
      } else if (cp >= 0xDC00 && cp <= 0xDFFF) {
        cp = 0xFFFD;
      }
      if (cp < 0x80) out.push(cp);
      else if (cp < 0x800) out.push(0xC0 | (cp >> 6), 0x80 | (cp & 0x3F));
      else if (cp < 0x10000) out.push(0xE0 | (cp >> 12), 0x80 | ((cp >> 6) & 0x3F), 0x80 | (cp & 0x3F));
      else out.push(0xF0 | (cp >> 18), 0x80 | ((cp >> 12) & 0x3F), 0x80 | ((cp >> 6) & 0x3F), 0x80 | (cp & 0x3F));
    }
    return new Uint8Array(out);
  }

  function decodeUtf8Bytes(bytes, fatal, ignoreBOM) {
    let i = 0;
    if (!ignoreBOM && bytes.length >= 3 && bytes[0] === 0xEF && bytes[1] === 0xBB && bytes[2] === 0xBF) {
      i = 3;
    }
    const chars = [];
    while (i < bytes.length) {
      const b0 = bytes[i++];
      let cp;
      let need;
      let min;
      if (b0 < 0x80) { chars.push(b0); continue; }
      if (b0 >= 0xC2 && b0 <= 0xDF) { cp = b0 & 0x1F; need = 1; min = 0x80; }
      else if (b0 >= 0xE0 && b0 <= 0xEF) { cp = b0 & 0x0F; need = 2; min = 0x800; }
      else if (b0 >= 0xF0 && b0 <= 0xF4) { cp = b0 & 0x07; need = 3; min = 0x10000; }
      else {
        if (fatal) throw new TypeError('The encoded data was not valid for encoding utf-8');
        chars.push(0xFFFD);
        continue;
      }
      let valid = true;
      if (i + need > bytes.length) valid = false;
      for (let k = 0; valid && k < need; k++) {
        const b = bytes[i + k];
        if ((b & 0xC0) !== 0x80) { valid = false; break; }
        cp = (cp << 6) | (b & 0x3F);
      }
      if (!valid) {
        if (fatal) throw new TypeError('The encoded data was not valid for encoding utf-8');
        chars.push(0xFFFD);
        continue;
      }
      i += need;
      if (cp < min || cp > 0x10FFFF || (cp >= 0xD800 && cp <= 0xDFFF)) {
        if (fatal) throw new TypeError('The encoded data was not valid for encoding utf-8');
        chars.push(0xFFFD);
        continue;
      }
      chars.push(cp);
    }
    let out = '';
    let chunk = [];
    for (let k = 0; k < chars.length; k++) {
      const cp = chars[k];
      if (cp > 0xFFFF) {
        const v = cp - 0x10000;
        chunk.push(0xD800 + (v >> 10), 0xDC00 + (v & 0x3FF));
      } else {
        chunk.push(cp);
      }
      if (chunk.length >= 4096) {
        out += String.fromCharCode.apply(null, chunk);
        chunk = [];
      }
    }
    if (chunk.length > 0) out += String.fromCharCode.apply(null, chunk);
    return out;
  }

  class TextEncoder {
    constructor() {
      this.encoding = 'utf-8';
    }
    encode(input) {
      return encodeUtf8Bytes(String(input === undefined ? '' : input));
    }
    encodeInto(source, destination) {
      const bytes = encodeUtf8Bytes(String(source));
      const view = destination instanceof Uint8Array
        ? destination
        : new Uint8Array(destination.buffer, destination.byteOffset || 0, destination.byteLength);
      const written = Math.min(bytes.length, view.length);
      for (let i = 0; i < written; i++) view[i] = bytes[i];
      return { read: String(source).length, written: written };
    }
  }

  const WINDOWS_1252 = [
    0x20AC, 0x81, 0x201A, 0x0192, 0x201E, 0x2026, 0x2020, 0x2021,
    0x02C6, 0x2030, 0x0160, 0x2039, 0x0152, 0x8D, 0x017D, 0x8F,
    0x90, 0x2018, 0x2019, 0x201C, 0x201D, 0x2022, 0x2013, 0x2014,
    0x02DC, 0x2122, 0x0161, 0x203A, 0x0153, 0x9D, 0x017E, 0x0178,
  ];

  class TextDecoder {
    constructor(label, options) {
      const name = String(label === undefined ? 'utf-8' : label).trim().toLowerCase();
      const opts = options && typeof options === 'object' ? options : {};
      if (name === 'utf-8' || name === 'utf8' || name === 'unicode-1-1-utf-8') {
        this.encoding = 'utf-8';
      } else if (name === 'windows-1252' || name === 'latin1' || name === 'iso-8859-1' || name === 'iso8859-1' || name === 'ascii' || name === 'us-ascii') {
        this.encoding = name === 'windows-1252' ? 'windows-1252' : 'windows-1252';
      } else {
        throw new RangeError("The encoding label provided ('" + label + "') is invalid.");
      }
      this.fatal = !!opts.fatal;
      this.ignoreBOM = !!opts.ignoreBOM;
    }
    decode(input) {
      if (input === undefined || input === null) return '';
      let bytes;
      if (input instanceof ArrayBuffer) {
        bytes = new Uint8Array(input);
      } else if (ArrayBuffer.isView(input)) {
        bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      } else {
        bytes = new Uint8Array(input);
      }
      if (this.encoding === 'utf-8') {
        return decodeUtf8Bytes(bytes, this.fatal, this.ignoreBOM);
      }
      let out = '';
      for (let i = 0; i < bytes.length; i++) {
        const b = bytes[i];
        const cp = b >= 0x80 && b <= 0x9F ? WINDOWS_1252[b - 0x80] : b;
        out += String.fromCharCode(cp);
      }
      return out;
    }
  }

  // -------------------------------------------------------------------
  // base64
  // -------------------------------------------------------------------

  const B64_CHARS = 'ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/';
  const B64_LOOKUP = {};
  for (let i = 0; i < B64_CHARS.length; i++) B64_LOOKUP[B64_CHARS.charAt(i)] = i;

  function bytesToBase64(bytes) {
    let out = '';
    for (let i = 0; i < bytes.length; i += 3) {
      const a = bytes[i];
      const hasB = i + 1 < bytes.length;
      const hasC = i + 2 < bytes.length;
      const b = hasB ? bytes[i + 1] : 0;
      const c = hasC ? bytes[i + 2] : 0;
      out += B64_CHARS.charAt(a >> 2);
      out += B64_CHARS.charAt(((a & 3) << 4) | (b >> 4));
      out += hasB ? B64_CHARS.charAt(((b & 15) << 2) | (c >> 6)) : '=';
      out += hasC ? B64_CHARS.charAt(c & 63) : '=';
    }
    return out;
  }

  function btoaFn(input) {
    const s = String(input);
    let out = '';
    for (let i = 0; i < s.length; i += 3) {
      const a = s.charCodeAt(i) & 0xFF;
      const hasB = i + 1 < s.length;
      const hasC = i + 2 < s.length;
      const b = hasB ? s.charCodeAt(i + 1) & 0xFF : 0;
      const c = hasC ? s.charCodeAt(i + 2) & 0xFF : 0;
      out += B64_CHARS.charAt(a >> 2);
      out += B64_CHARS.charAt(((a & 3) << 4) | (b >> 4));
      out += hasB ? B64_CHARS.charAt(((b & 15) << 2) | (c >> 6)) : '=';
      out += hasC ? B64_CHARS.charAt(c & 63) : '=';
    }
    return out;
  }

  function atobFn(input) {
    let s = String(input).replace(/[\t\n\f\r ]/g, '');
    if (s.length % 4 === 1) {
      throw new DOMException("Failed to execute 'atob': The string to be decoded is not correctly encoded.", 'InvalidCharacterError');
    }
    while (s.length % 4 !== 0) s += '=';
    let out = '';
    let buffer = 0;
    let bits = 0;
    for (let i = 0; i < s.length; i++) {
      const ch = s.charAt(i);
      if (ch === '=') break;
      const v = B64_LOOKUP[ch];
      if (v === undefined) {
        throw new DOMException("Failed to execute 'atob': The string to be decoded is not correctly encoded.", 'InvalidCharacterError');
      }
      buffer = (buffer << 6) | v;
      bits += 6;
      if (bits >= 8) {
        bits -= 8;
        out += String.fromCharCode((buffer >> bits) & 0xFF);
      }
    }
    return out;
  }

  // -------------------------------------------------------------------
  // Blob / File / FormData / Headers / Request / Response
  // -------------------------------------------------------------------

  function copyBytes(bytes) {
    const out = new Uint8Array(bytes.length);
    out.set(bytes);
    return out;
  }

  function concatBytes(chunks) {
    let total = 0;
    for (let i = 0; i < chunks.length; i++) total += chunks[i].length;
    const out = new Uint8Array(total);
    let offset = 0;
    for (let i = 0; i < chunks.length; i++) {
      out.set(chunks[i], offset);
      offset += chunks[i].length;
    }
    return out;
  }

  class Blob {
    constructor(parts, options) {
      const opts = options && typeof options === 'object' ? options : {};
      const chunks = [];
      if (parts !== undefined && parts !== null) {
        const list = Array.isArray(parts) ? parts : [parts];
        for (let i = 0; i < list.length; i++) {
          const part = list[i];
          let bytes;
          if (part instanceof Blob) bytes = part._bytes;
          else if (part instanceof ArrayBuffer) bytes = new Uint8Array(part);
          else if (ArrayBuffer.isView(part)) bytes = new Uint8Array(part.buffer, part.byteOffset, part.byteLength);
          else bytes = encodeUtf8Bytes(String(part));
          chunks.push(copyBytes(bytes));
        }
      }
      defineHidden(this, '_bytes', concatBytes(chunks), false);
      let type = opts.type === undefined ? '' : String(opts.type);
      if (/[^\x20-\x7E]/.test(type)) type = '';
      this.type = type.toLowerCase();
    }
    get size() {
      return this._bytes.length;
    }
    slice(start, end, contentType) {
      const len = this._bytes.length;
      let s = start === undefined ? 0 : Number(start) || 0;
      let e = end === undefined ? len : Number(end) || 0;
      if (s < 0) s = Math.max(0, len + s); else s = Math.min(len, s);
      if (e < 0) e = Math.max(0, len + e); else e = Math.min(len, e);
      if (e < s) e = s;
      return new Blob([this._bytes.subarray(s, e)], { type: contentType === undefined ? '' : String(contentType) });
    }
    arrayBuffer() {
      const copy = copyBytes(this._bytes);
      return Promise.resolve(copy.buffer);
    }
    bytes() {
      return Promise.resolve(copyBytes(this._bytes));
    }
    text() {
      return Promise.resolve(decodeUtf8Bytes(this._bytes, false, false));
    }
  }

  class File extends Blob {
    constructor(parts, name, options) {
      super(parts, options);
      this.name = String(name === undefined ? '' : name);
      this.lastModified = options && options.lastModified !== undefined ? Number(options.lastModified) : Date.now();
    }
  }

  class FormData {
    constructor() {
      defineHidden(this, '_entries', [], true);
    }
    append(name, value, filename) {
      let v = value;
      if (v instanceof Blob && !(v instanceof File)) {
        v = new File([v], filename === undefined ? 'blob' : String(filename), { type: v.type });
      } else if (typeof v !== 'string' && !(v instanceof Blob)) {
        v = String(v);
      }
      this._entries.push([String(name), v]);
    }
    delete(name) {
      const key = String(name);
      this._entries = this._entries.filter(function (pair) { return pair[0] !== key; });
    }
    get(name) {
      const key = String(name);
      for (let i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === key) return this._entries[i][1];
      }
      return null;
    }
    getAll(name) {
      const key = String(name);
      const out = [];
      for (let i = 0; i < this._entries.length; i++) {
        if (this._entries[i][0] === key) out.push(this._entries[i][1]);
      }
      return out;
    }
    has(name) {
      return this.get(name) !== null;
    }
    set(name, value, filename) {
      const key = String(name);
      this.delete(key);
      this.append(key, value, filename);
    }
    forEach(cb, thisArg) {
      for (let i = 0; i < this._entries.length; i++) {
        cb.call(thisArg, this._entries[i][1], this._entries[i][0], this);
      }
    }
    entries() {
      return this._entries.map(function (p) { return [p[0], p[1]]; })[Symbol.iterator]();
    }
    keys() {
      return this._entries.map(function (p) { return p[0]; })[Symbol.iterator]();
    }
    values() {
      return this._entries.map(function (p) { return p[1]; })[Symbol.iterator]();
    }
    [Symbol.iterator]() {
      return this.entries();
    }
  }

  class Headers {
    constructor(init) {
      defineHidden(this, '_map', new Map(), true);
      if (init === undefined || init === null) return;
      if (init instanceof Headers) {
        init.forEach(function (value, name) {
          this._map.set(name.toLowerCase(), { name: name, value: value });
        }, this);
      } else if (Array.isArray(init)) {
        for (let i = 0; i < init.length; i++) {
          const pair = init[i];
          if (pair && pair.length >= 2) this.append(pair[0], pair[1]);
        }
      } else if (typeof init === 'object') {
        const keys = Object.keys(init);
        for (let i = 0; i < keys.length; i++) this.append(keys[i], init[keys[i]]);
      }
    }
    _key(name) {
      return String(name).trim().toLowerCase();
    }
    append(name, value) {
      const key = this._key(name);
      const val = String(value).trim();
      if (this._map.has(key)) {
        const existing = this._map.get(key);
        existing.value = existing.value === '' ? val : existing.value + ', ' + val;
      } else {
        this._map.set(key, { name: String(name), value: val });
      }
    }
    delete(name) {
      this._map.delete(this._key(name));
    }
    get(name) {
      const entry = this._map.get(this._key(name));
      return entry ? entry.value : null;
    }
    has(name) {
      return this._map.has(this._key(name));
    }
    set(name, value) {
      const key = this._key(name);
      this._map.set(key, { name: String(name), value: String(value).trim() });
    }
    forEach(cb, thisArg) {
      const entries = Array.from(this._map.values());
      for (let i = 0; i < entries.length; i++) {
        cb.call(thisArg, entries[i].value, entries[i].name, this);
      }
    }
    entries() {
      const entries = Array.from(this._map.values()).map(function (e) { return [e.name, e.value]; });
      return entries[Symbol.iterator]();
    }
    keys() {
      return Array.from(this._map.values()).map(function (e) { return e.name; })[Symbol.iterator]();
    }
    values() {
      return Array.from(this._map.values()).map(function (e) { return e.value; })[Symbol.iterator]();
    }
    [Symbol.iterator]() {
      return this.entries();
    }
  }

  function escapeFormQuoted(value) {
    return String(value).replace(/\\/g, '\\\\').replace(/"/g, '\\"').replace(/\r/g, '%0D').replace(/\n/g, '%0A');
  }

  function encodeFormData(formData) {
    const boundary = '----BrowserFormBoundary' + Math.random().toString(16).slice(2) + Date.now().toString(16);
    const chunks = [];
    for (let i = 0; i < formData._entries.length; i++) {
      const name = formData._entries[i][0];
      const value = formData._entries[i][1];
      if (value instanceof Blob) {
        const filename = value instanceof File ? value.name : 'blob';
        const head = '--' + boundary + '\r\nContent-Disposition: form-data; name="' +
          escapeFormQuoted(name) + '"; filename="' + escapeFormQuoted(filename) +
          '"\r\nContent-Type: ' + (value.type || 'application/octet-stream') + '\r\n\r\n';
        chunks.push(encodeUtf8Bytes(head));
        chunks.push(value._bytes);
        chunks.push(encodeUtf8Bytes('\r\n'));
      } else {
        const head = '--' + boundary + '\r\nContent-Disposition: form-data; name="' +
          escapeFormQuoted(name) + '"\r\n\r\n' + String(value) + '\r\n';
        chunks.push(encodeUtf8Bytes(head));
      }
    }
    chunks.push(encodeUtf8Bytes('--' + boundary + '--\r\n'));
    return {
      bytes: concatBytes(chunks),
      contentType: 'multipart/form-data; boundary=' + boundary,
    };
  }

  function bodyToBytes(body) {
    if (body === undefined || body === null) return { bytes: null, contentType: null };
    if (typeof body === 'string') return { bytes: encodeUtf8Bytes(body), contentType: 'text/plain;charset=UTF-8' };
    if (body instanceof URLSearchParams) {
      return { bytes: encodeUtf8Bytes(body.toString()), contentType: 'application/x-www-form-urlencoded;charset=UTF-8' };
    }
    if (body instanceof FormData) return encodeFormData(body);
    if (body instanceof Blob) return { bytes: body._bytes, contentType: body.type || null };
    if (body instanceof ArrayBuffer) return { bytes: new Uint8Array(body), contentType: null };
    if (ArrayBuffer.isView(body)) {
      return { bytes: new Uint8Array(body.buffer, body.byteOffset, body.byteLength), contentType: null };
    }
    return { bytes: encodeUtf8Bytes(String(body)), contentType: 'text/plain;charset=UTF-8' };
  }

  class Request {
    constructor(input, init) {
      const opts = init && typeof init === 'object' ? init : {};
      let base = null;
      let rawUrl;
      if (input instanceof Request) {
        base = input;
        rawUrl = input.url;
      } else if (input instanceof URL) {
        rawUrl = input.href;
      } else {
        rawUrl = String(input);
      }
      this.url = new URL(rawUrl, documentObj.URL).href;
      this.method = String(opts.method !== undefined ? opts.method : (base ? base.method : 'GET')).toUpperCase();
      this.headers = new Headers(opts.headers !== undefined ? opts.headers : (base ? base.headers : undefined));
      let converted;
      if (opts.body !== undefined) {
        converted = bodyToBytes(opts.body);
      } else if (base) {
        converted = { bytes: base._bodyBytes, contentType: base.headers.get('content-type') };
      } else {
        converted = { bytes: null, contentType: null };
      }
      if (converted.bytes !== null && converted.contentType && !this.headers.has('content-type')) {
        this.headers.set('content-type', converted.contentType);
      }
      defineHidden(this, '_bodyBytes', converted.bytes, true);
      defineHidden(this, '_bodyUsed', false, true);
      this.credentials = opts.credentials || (base ? base.credentials : 'same-origin');
      this.mode = opts.mode || (base ? base.mode : 'cors');
      this.cache = opts.cache || (base ? base.cache : 'default');
      this.redirect = opts.redirect || (base ? base.redirect : 'follow');
      this.referrer = opts.referrer || (base ? base.referrer : 'about:client');
      this.referrerPolicy = opts.referrerPolicy || (base ? base.referrerPolicy : '');
      this.integrity = opts.integrity || (base ? base.integrity : '');
      this.keepalive = opts.keepalive !== undefined ? !!opts.keepalive : (base ? base.keepalive : false);
      this.signal = opts.signal !== undefined ? opts.signal : (base ? base.signal : null);
    }
    get bodyUsed() {
      return this._bodyUsed;
    }
    _consume() {
      if (this._bodyUsed) throw new TypeError('Body has already been consumed.');
      this._bodyUsed = true;
      return this._bodyBytes || new Uint8Array(0);
    }
    arrayBuffer() {
      try {
        const bytes = this._consume();
        const copy = copyBytes(bytes);
        return Promise.resolve(copy.buffer);
      } catch (e) {
        return Promise.reject(e);
      }
    }
    text() {
      try {
        return Promise.resolve(decodeUtf8Bytes(this._consume(), false, false));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    json() {
      try {
        return Promise.resolve(JSON.parse(decodeUtf8Bytes(this._consume(), false, false)));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    blob() {
      try {
        const bytes = copyBytes(this._consume());
        const type = this.headers.get('content-type') || '';
        return Promise.resolve(new Blob([bytes], { type: type }));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    clone() {
      if (this._bodyUsed) throw new TypeError('Cannot clone a Request whose body has already been used.');
      const copy = new Request(this.url, {
        method: this.method,
        headers: this.headers,
        signal: this.signal,
        credentials: this.credentials,
        mode: this.mode,
        cache: this.cache,
        redirect: this.redirect,
        referrer: this.referrer,
        referrerPolicy: this.referrerPolicy,
        integrity: this.integrity,
        keepalive: this.keepalive,
      });
      defineHidden(copy, '_bodyBytes', this._bodyBytes ? copyBytes(this._bodyBytes) : null, true);
      return copy;
    }
  }

  class Response {
    constructor(body, init) {
      const opts = init && typeof init === 'object' ? init : {};
      const status = opts.status === undefined ? 200 : Number(opts.status);
      if (!isFinite(status) || status < 0 || status > 599 || (status > 0 && status < 200)) {
        throw new RangeError("Failed to construct 'Response': The status provided (" + opts.status + ") is outside the range [200, 599].");
      }
      this.status = status;
      this.statusText = opts.statusText === undefined ? '' : String(opts.statusText);
      this.headers = new Headers(opts.headers);
      this.url = opts.url === undefined ? '' : String(opts.url);
      this.type = opts.type === undefined ? 'default' : String(opts.type);
      this.redirected = !!opts.redirected;
      const converted = bodyToBytes(body);
      defineHidden(this, '_bodyBytes', converted.bytes, true);
      defineHidden(this, '_bodyUsed', false, true);
      if (converted.bytes !== null && converted.contentType && !this.headers.has('content-type')) {
        this.headers.set('content-type', converted.contentType);
      }
    }
    get ok() {
      return this.status >= 200 && this.status < 300;
    }
    get bodyUsed() {
      return this._bodyUsed;
    }
    _consume() {
      if (this._bodyUsed) throw new TypeError('Body has already been consumed.');
      this._bodyUsed = true;
      return this._bodyBytes || new Uint8Array(0);
    }
    arrayBuffer() {
      try {
        const bytes = this._consume();
        const copy = copyBytes(bytes);
        return Promise.resolve(copy.buffer);
      } catch (e) {
        return Promise.reject(e);
      }
    }
    bytes() {
      try {
        return Promise.resolve(copyBytes(this._consume()));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    text() {
      try {
        return Promise.resolve(decodeUtf8Bytes(this._consume(), false, false));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    json() {
      try {
        return Promise.resolve(JSON.parse(decodeUtf8Bytes(this._consume(), false, false)));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    blob() {
      try {
        const bytes = copyBytes(this._consume());
        const type = this.headers.get('content-type') || '';
        return Promise.resolve(new Blob([bytes], { type: type }));
      } catch (e) {
        return Promise.reject(e);
      }
    }
    clone() {
      if (this._bodyUsed) throw new TypeError('Cannot clone a Response whose body has already been used.');
      const copy = new Response(null, {
        status: this.status,
        statusText: this.statusText,
        headers: this.headers,
        url: this.url,
        type: this.type,
        redirected: this.redirected,
      });
      defineHidden(copy, '_bodyBytes', this._bodyBytes ? copyBytes(this._bodyBytes) : null, true);
      return copy;
    }
  }
  Response.error = function () {
    return new Response(null, { status: 0, type: 'error' });
  };
  Response.redirect = function (url, status) {
    const code = status === undefined ? 302 : Number(status);
    if (code !== 301 && code !== 302 && code !== 303 && code !== 307 && code !== 308) {
      throw new RangeError("Failed to execute 'redirect' on 'Response': Invalid status code");
    }
    const headers = new Headers();
    headers.set('location', new URL(String(url), documentObj.URL).href);
    return new Response(null, { status: code, headers: headers });
  };
  Response.json = function (data, init) {
    const opts = init && typeof init === 'object' ? Object.assign({}, init) : {};
    opts.headers = new Headers(opts.headers);
    opts.headers.set('content-type', 'application/json');
    return new Response(JSON.stringify(data), opts);
  };

  // -------------------------------------------------------------------
  // AbortController / AbortSignal
  // -------------------------------------------------------------------

  function AbortSignal() {
    throw new TypeError('Illegal constructor');
  }
  AbortSignal.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(AbortSignal.prototype, 'constructor', {
    value: AbortSignal, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(AbortSignal.prototype, {
    aborted: {
      configurable: true, enumerable: true,
      get: function () { return !!this._aborted; },
    },
    reason: {
      configurable: true, enumerable: true,
      get: function () { return this._reason; },
    },
  });
  AbortSignal.prototype.throwIfAborted = function () {
    if (this._aborted) throw this._reason;
  };

  function createAbortSignal() {
    const signal = Object.create(AbortSignal.prototype);
    defineHidden(signal, '_aborted', false, true);
    defineHidden(signal, '_reason', undefined, true);
    signal.onabort = null;
    return signal;
  }

  function abortSignal(signal, reason) {
    if (!signal || signal._aborted) return;
    signal._aborted = true;
    signal._reason = reason === undefined
      ? new DOMException('The operation was aborted.', 'AbortError')
      : reason;
    dispatchEventObject(signal, new Event('abort'), false);
  }

  AbortSignal.abort = function (reason) {
    const signal = createAbortSignal();
    abortSignal(signal, reason);
    return signal;
  };
  AbortSignal.timeout = function (ms) {
    const controller = new AbortController();
    const delay = Number(ms);
    setTimeout(function () {
      abortSignal(controller.signal, new DOMException('The operation timed out.', 'TimeoutError'));
    }, isFinite(delay) && delay > 0 ? delay : 0);
    return controller.signal;
  };

  function AbortController() {
    if (!(this instanceof AbortController)) {
      throw new TypeError("Failed to construct 'AbortController': Please use the 'new' operator.");
    }
    defineHidden(this, '_signal', createAbortSignal(), false);
  }
  Object.defineProperty(AbortController.prototype, 'signal', {
    configurable: true, enumerable: true,
    get: function () { return this._signal; },
  });
  AbortController.prototype.abort = function (reason) {
    abortSignal(this._signal, reason);
  };

  // -------------------------------------------------------------------
  // crypto
  // -------------------------------------------------------------------

  const cryptoObj = {
    getRandomValues(array) {
      if (!ArrayBuffer.isView(array)) {
        throw new TypeError("Failed to execute 'getRandomValues': parameter 1 is not of type 'ArrayBufferView'.");
      }
      if (array.byteLength > 65536) {
        throw new DOMException("The ArrayBufferView's byte length exceeds 65536.", 'QuotaExceededError');
      }
      if (array.byteLength === 0) return array;
      const random = new Uint8Array(__native.randomBytes(array.byteLength));
      const target = new Uint8Array(array.buffer, array.byteOffset, array.byteLength);
      target.set(random);
      return array;
    },
    randomUUID() {
      const b = new Uint8Array(__native.randomBytes(16));
      b[6] = (b[6] & 0x0F) | 0x40;
      b[8] = (b[8] & 0x3F) | 0x80;
      let hex = '';
      for (let i = 0; i < 16; i++) {
        if (i === 4 || i === 6 || i === 8 || i === 10) hex += '-';
        hex += (b[i] < 16 ? '0' : '') + b[i].toString(16);
      }
      return hex;
    },
  };

  // -------------------------------------------------------------------
  // fetch
  // -------------------------------------------------------------------

  function nativeFetchRaw(url, method, bodyBytes, contentType) {
    let body = null;
    if (bodyBytes !== null && bodyBytes !== undefined) {
      body = bytesToBase64(bodyBytes);
    }
    const raw = __native.fetch(
      String(url),
      String(method || 'GET'),
      body,
      contentType === undefined || contentType === null ? null : String(contentType)
    );
    if (raw.error !== undefined && raw.error !== null) {
      return { error: String(raw.error) };
    }
    return {
      ok: !!raw.ok,
      status: Number(raw.status) || 0,
      url: raw.url === undefined || raw.url === null ? '' : String(raw.url),
      contentType: raw.contentType === undefined || raw.contentType === null || raw.contentType === ''
        ? null
        : String(raw.contentType),
      body: raw.body,
      text: raw.text === undefined || raw.text === null ? '' : String(raw.text),
    };
  }

  function responseFromRaw(raw) {
    const bytes = raw.body instanceof ArrayBuffer
      ? new Uint8Array(raw.body)
      : new Uint8Array(0);
    const headers = new Headers();
    if (raw.contentType) headers.set('content-type', raw.contentType);
    const response = new Response(null, {
      status: raw.status,
      headers: headers,
      url: raw.url,
      type: 'basic',
    });
    defineHidden(response, '_bodyBytes', copyBytes(bytes), true);
    return response;
  }

  function fetchFn(input, options) {
    let request;
    try {
      request = new Request(input, options);
    } catch (e) {
      return Promise.reject(e);
    }
    if (request.signal && request.signal.aborted) {
      return Promise.reject(request.signal.reason || new DOMException('The operation was aborted.', 'AbortError'));
    }
    const raw = nativeFetchRaw(
      request.url,
      request.method,
      request._bodyBytes,
      request.headers.get('content-type')
    );
    if (raw.error !== undefined) {
      return Promise.reject(new TypeError(raw.error || 'Failed to fetch'));
    }
    if (request.signal && request.signal.aborted) {
      return Promise.reject(request.signal.reason || new DOMException('The operation was aborted.', 'AbortError'));
    }
    return Promise.resolve(responseFromRaw(raw));
  }

  // -------------------------------------------------------------------
  // XMLHttpRequest
  // -------------------------------------------------------------------

  function XMLHttpRequest() {
    if (!(this instanceof XMLHttpRequest)) {
      throw new TypeError("Failed to construct 'XMLHttpRequest': Please use the 'new' operator.");
    }
    defineHidden(this, '_method', 'GET', true);
    defineHidden(this, '_url', '', true);
    defineHidden(this, '_async', true, true);
    defineHidden(this, '_requestHeaders', [], true);
    defineHidden(this, '_sendFlag', false, true);
    defineHidden(this, '_sendTimer', null, true);
    defineHidden(this, '_aborted', false, true);
    defineHidden(this, '_readyState', 0, true);
    defineHidden(this, '_status', 0, true);
    defineHidden(this, '_statusText', '', true);
    defineHidden(this, '_responseText', '', true);
    defineHidden(this, '_response', null, true);
    defineHidden(this, '_responseType', '', true);
    defineHidden(this, '_responseURL', '', true);
    defineHidden(this, '_contentType', null, true);
    defineHidden(this, '_requestBodyBytes', null, true);
    defineHidden(this, '_requestContentType', null, true);
    this.timeout = 0;
    this.withCredentials = false;
    this.onreadystatechange = null;
    this.onload = null;
    this.onerror = null;
    this.onabort = null;
    this.onloadend = null;
    this.onprogress = null;
    this.ontimeout = null;
    this.upload = Object.create(EventTarget.prototype);
    this.upload.onloadstart = null;
    this.upload.onprogress = null;
    this.upload.onload = null;
    this.upload.onloadend = null;
    this.upload.onerror = null;
  }
  XMLHttpRequest.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(XMLHttpRequest.prototype, 'constructor', {
    value: XMLHttpRequest, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(XMLHttpRequest.prototype, {
    readyState: {
      configurable: true, enumerable: true,
      get: function () { return this._readyState; },
    },
    status: {
      configurable: true, enumerable: true,
      get: function () { return this._status; },
    },
    statusText: {
      configurable: true, enumerable: true,
      get: function () { return this._statusText; },
    },
    responseText: {
      configurable: true, enumerable: true,
      get: function () { return this._responseText; },
    },
    response: {
      configurable: true, enumerable: true,
      get: function () {
        if (this._responseType === '' || this._responseType === 'text') {
          return this._responseText;
        }
        return this._response;
      },
    },
    responseType: {
      configurable: true, enumerable: true,
      get: function () { return this._responseType; },
      set: function (value) {
        const v = String(value);
        if (v !== '' && v !== 'text' && v !== 'json' && v !== 'arraybuffer' && v !== 'blob' && v !== 'document') {
          throw new DOMException("The provided value '" + v + "' is not a valid enum value of type XMLHttpRequestResponseType.", 'TypeMismatchError');
        }
        this._responseType = v;
      },
    },
    responseURL: {
      configurable: true, enumerable: true,
      get: function () { return this._responseURL; },
    },
  });
  XMLHttpRequest.prototype._setState = function (state) {
    this._readyState = state;
    dispatchEventObject(this, new Event('readystatechange'), false);
  };
  XMLHttpRequest.prototype._dispatch = function (type, loaded, total) {
    dispatchEventObject(this, new ProgressEvent(type, {
      lengthComputable: total > 0,
      loaded: loaded === undefined ? 0 : loaded,
      total: total === undefined ? 0 : total,
    }), false);
  };
  XMLHttpRequest.prototype._dispatchUpload = function (type, loaded, total) {
    if (!this.upload) return;
    dispatchEventObject(this.upload, new ProgressEvent(type, {
      lengthComputable: total > 0,
      loaded: loaded === undefined ? 0 : loaded,
      total: total === undefined ? 0 : total,
    }), false);
  };
  XMLHttpRequest.prototype.open = function (method, url, async, _user, _password) {
    if (this._sendTimer !== null) {
      clearTimeout(this._sendTimer);
      this._sendTimer = null;
    }
    this._method = String(method === undefined ? 'GET' : method).toUpperCase();
    let resolved;
    try {
      resolved = new URL(String(url), documentObj.URL).href;
    } catch (_e) {
      resolved = String(url);
    }
    this._url = resolved;
    this._async = async === undefined ? true : !!async;
    this._requestHeaders = [];
    this._sendFlag = false;
    this._aborted = false;
    this._status = 0;
    this._statusText = '';
    this._responseText = '';
    this._response = null;
    this._responseURL = '';
    this._contentType = null;
    this._requestBodyBytes = null;
    this._requestContentType = null;
    this._setState(1);
  };
  XMLHttpRequest.prototype.setRequestHeader = function (name, value) {
    if (this._readyState !== 1 || this._sendFlag) {
      throw new DOMException("Failed to execute 'setRequestHeader' on 'XMLHttpRequest': The object's state must be OPENED.", 'InvalidStateError');
    }
    const key = String(name).trim();
    const val = String(value).trim();
    if (key === '') throw new DOMException('Invalid header name', 'SyntaxError');
    for (let i = 0; i < this._requestHeaders.length; i++) {
      if (this._requestHeaders[i][0].toLowerCase() === key.toLowerCase()) {
        this._requestHeaders[i][1] = this._requestHeaders[i][1] === '' ? val : this._requestHeaders[i][1] + ', ' + val;
        return;
      }
    }
    this._requestHeaders.push([key, val]);
  };
  XMLHttpRequest.prototype._headerValue = function (name) {
    const want = String(name).toLowerCase();
    for (let i = 0; i < this._requestHeaders.length; i++) {
      if (this._requestHeaders[i][0].toLowerCase() === want) return this._requestHeaders[i][1];
    }
    return null;
  };
  XMLHttpRequest.prototype.send = function (body) {
    if (this._readyState !== 1 || this._sendFlag) {
      throw new DOMException("Failed to execute 'send' on 'XMLHttpRequest': The object's state must be OPENED.", 'InvalidStateError');
    }
    this._sendFlag = true;
    this._aborted = false;
    let bytes = null;
    let contentType = this._headerValue('content-type');
    if (body !== undefined && body !== null) {
      if (body instanceof FormData) {
        const encoded = encodeFormData(body);
        bytes = encoded.bytes;
        if (!contentType) contentType = encoded.contentType;
      } else if (body instanceof Blob) {
        bytes = body._bytes;
        if (!contentType && body.type) contentType = body.type;
      } else if (body instanceof URLSearchParams) {
        bytes = encodeUtf8Bytes(body.toString());
        if (!contentType) contentType = 'application/x-www-form-urlencoded;charset=UTF-8';
      } else if (body instanceof ArrayBuffer) {
        bytes = new Uint8Array(body);
      } else if (ArrayBuffer.isView(body)) {
        bytes = new Uint8Array(body.buffer, body.byteOffset, body.byteLength);
      } else {
        bytes = encodeUtf8Bytes(String(body));
        if (!contentType) contentType = 'text/plain;charset=UTF-8';
      }
    }
    this._requestBodyBytes = bytes;
    this._requestContentType = contentType;
    if (this._async === false) {
      this._performSend();
    } else {
      const self = this;
      this._sendTimer = setTimeout(function () {
        self._sendTimer = null;
        if (self._aborted || !self._sendFlag) return;
        self._performSend();
      }, 0);
    }
  };
  XMLHttpRequest.prototype._performSend = function () {
    if (this._aborted || !this._sendFlag) return;
    this._dispatchUpload('loadstart', 0, this._requestBodyBytes ? this._requestBodyBytes.length : 0);
    const raw = nativeFetchRaw(this._url, this._method, this._requestBodyBytes, this._requestContentType);
    if (this._aborted) return;
    if (raw.error !== undefined) {
      this._status = 0;
      this._statusText = '';
      this._responseText = '';
      this._response = null;
      this._sendFlag = false;
      this._setState(4);
      this._dispatchUpload('error', 0, 0);
      this._dispatch('error', 0, 0);
      this._dispatch('loadend', 0, 0);
      return;
    }
    this._status = raw.status;
    this._statusText = '';
    this._responseURL = raw.url;
    this._contentType = raw.contentType;
    const total = raw.body instanceof ArrayBuffer ? raw.body.byteLength : 0;
    this._setState(2);
    this._setState(3);
    const type = this._responseType;
    if (type === 'json') {
      this._responseText = raw.text;
      try {
        this._response = JSON.parse(raw.text);
      } catch (_e) {
        this._response = null;
      }
    } else if (type === 'arraybuffer') {
      this._response = raw.body instanceof ArrayBuffer ? raw.body : new ArrayBuffer(0);
      this._responseText = '';
    } else if (type === 'blob') {
      const bytes = raw.body instanceof ArrayBuffer ? new Uint8Array(raw.body) : new Uint8Array(0);
      this._response = new Blob([bytes], { type: raw.contentType || '' });
      this._responseText = '';
    } else {
      this._responseText = raw.text;
      this._response = raw.text;
    }
    this._dispatchUpload('progress', total, total);
    this._dispatchUpload('load', total, total);
    this._dispatchUpload('loadend', total, total);
    this._sendFlag = false;
    this._setState(4);
    this._dispatch('progress', total, total);
    this._dispatch('load', total, total);
    this._dispatch('loadend', total, total);
  };
  XMLHttpRequest.prototype.abort = function () {
    if (this._sendTimer !== null) {
      clearTimeout(this._sendTimer);
      this._sendTimer = null;
    }
    if (this._readyState === 1 && !this._sendFlag) {
      this._readyState = 0;
      return;
    }
    this._aborted = true;
    if (this._readyState !== 0 && this._readyState !== 4) {
      this._sendFlag = false;
      this._setState(4);
      this._dispatch('abort', 0, 0);
      this._dispatch('loadend', 0, 0);
      this._readyState = 0;
      this._status = 0;
      this._responseText = '';
      this._response = null;
    } else {
      this._sendFlag = false;
    }
  };
  XMLHttpRequest.prototype.getResponseHeader = function (name) {
    if (this._readyState < 2) return null;
    const want = String(name).toLowerCase();
    if (want === 'content-type' && this._contentType) return this._contentType;
    return null;
  };
  XMLHttpRequest.prototype.getAllResponseHeaders = function () {
    if (this._readyState < 2 || !this._contentType) return '';
    return 'content-type: ' + this._contentType + '\r\n';
  };

  // -------------------------------------------------------------------
  // MessageChannel / MessagePort
  // -------------------------------------------------------------------

  function MessagePort() {
    throw new TypeError('Illegal constructor');
  }
  MessagePort.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(MessagePort.prototype, 'constructor', {
    value: MessagePort, writable: true, enumerable: false, configurable: true,
  });
  MessagePort.prototype.start = function () {
    this._started = true;
  };
  MessagePort.prototype.close = function () {
    this._closed = true;
    this._entangled = null;
  };
  MessagePort.prototype.postMessage = function (message) {
    if (this._closed) return;
    const target = this._entangled;
    if (!target || target._closed) return;
    const origin = locationObj.origin;
    setTimeout(function () {
      if (target._closed) return;
      dispatchEventObject(target, new MessageEvent('message', {
        data: message,
        origin: origin,
        ports: [],
      }), false);
    }, 0);
  };

  function createMessagePort() {
    const port = Object.create(MessagePort.prototype);
    defineHidden(port, '_entangled', null, true);
    defineHidden(port, '_closed', false, true);
    defineHidden(port, '_started', false, true);
    port.onmessage = null;
    port.onmessageerror = null;
    return port;
  }

  function MessageChannel() {
    if (!(this instanceof MessageChannel)) {
      throw new TypeError("Failed to construct 'MessageChannel': Please use the 'new' operator.");
    }
    const port1 = createMessagePort();
    const port2 = createMessagePort();
    port1._entangled = port2;
    port2._entangled = port1;
    this.port1 = port1;
    this.port2 = port2;
  }

  // -------------------------------------------------------------------
  // matchMedia / screen
  // -------------------------------------------------------------------

  function cssLengthPx(value) {
    const v = String(value).trim().toLowerCase();
    if (v.endsWith('px')) return parseFloat(v);
    if (v.endsWith('rem') || v.endsWith('em')) return parseFloat(v) * 16;
    if (v.endsWith('vw')) return parseFloat(v) * (windowObj.innerWidth || 0) / 100;
    if (v.endsWith('vh')) return parseFloat(v) * (windowObj.innerHeight || 0) / 100;
    return parseFloat(v);
  }

  function evalMediaFeature(inner) {
    const text = String(inner).trim().toLowerCase();
    const colon = text.indexOf(':');
    const name = (colon >= 0 ? text.slice(0, colon) : text).trim();
    const value = colon >= 0 ? text.slice(colon + 1).trim() : '';
    const vw = windowObj.innerWidth || 0;
    const vh = windowObj.innerHeight || 0;
    const dpr = windowObj.devicePixelRatio || 1;
    if (name === 'width') return vw === cssLengthPx(value);
    if (name === 'min-width') return vw >= cssLengthPx(value);
    if (name === 'max-width') return vw <= cssLengthPx(value);
    if (name === 'height') return vh === cssLengthPx(value);
    if (name === 'min-height') return vh >= cssLengthPx(value);
    if (name === 'max-height') return vh <= cssLengthPx(value);
    if (name === 'orientation') return value === (vh >= vw ? 'portrait' : 'landscape');
    if (name === 'prefers-color-scheme') {
      return value === (__native.prefersDark() ? 'dark' : 'light');
    }
    if (name === 'prefers-reduced-motion') {
      return value === (__native.prefersReducedMotion() ? 'reduce' : 'no-preference');
    }
    if (name === 'min-resolution' || name === 'min-device-pixel-ratio') {
      const n = value.endsWith('dppx') || value.endsWith('x') ? parseFloat(value) : parseFloat(value) / 96;
      return dpr >= n;
    }
    if (name === 'max-resolution' || name === 'max-device-pixel-ratio') {
      const n = value.endsWith('dppx') || value.endsWith('x') ? parseFloat(value) : parseFloat(value) / 96;
      return dpr <= n;
    }
    if (name === 'color' || name === 'min-color') return true;
    return false;
  }

  function evalMediaQuery(query) {
    const text = String(query === undefined ? '' : query);
    const queries = text.split(',');
    for (let q = 0; q < queries.length; q++) {
      let part = queries[q].trim().toLowerCase();
      if (part === '') continue;
      let negate = false;
      if (part.indexOf('not ') === 0) {
        negate = true;
        part = part.slice(4).trim();
      } else if (part.indexOf('only ') === 0) {
        part = part.slice(5).trim();
      }
      let result = true;
      const segments = part.split(/\s+and\s+/);
      for (let i = 0; i < segments.length; i++) {
        const seg = segments[i].trim();
        if (seg === '') continue;
        let ok;
        if (seg.charAt(0) === '(' && seg.charAt(seg.length - 1) === ')') {
          ok = evalMediaFeature(seg.slice(1, -1));
        } else if (seg === 'all' || seg === 'screen') {
          ok = true;
        } else if (seg === 'print' || seg === 'speech') {
          ok = false;
        } else {
          ok = false;
        }
        if (!ok) {
          result = false;
          break;
        }
      }
      if (negate) result = !result;
      if (result) return true;
    }
    return false;
  }

  function MediaQueryList(media) {
    if (!(this instanceof MediaQueryList)) {
      throw new TypeError("Failed to construct 'MediaQueryList': Please use the 'new' operator.");
    }
    defineHidden(this, '_media', String(media === undefined ? '' : media), false);
    defineHidden(this, '_matches', evalMediaQuery(media), false);
    this.onchange = null;
  }
  MediaQueryList.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(MediaQueryList.prototype, 'constructor', {
    value: MediaQueryList, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(MediaQueryList.prototype, {
    media: {
      configurable: true, enumerable: true,
      get: function () { return this._media; },
    },
    matches: {
      configurable: true, enumerable: true,
      get: function () { return this._matches; },
    },
  });
  MediaQueryList.prototype.addListener = function (callback) {
    this.addEventListener('change', callback);
  };
  MediaQueryList.prototype.removeListener = function (callback) {
    this.removeEventListener('change', callback);
  };

  const screenObj = {};
  Object.defineProperties(screenObj, {
    width: { enumerable: true, get: function () { return Math.round(windowObj.innerWidth); } },
    height: { enumerable: true, get: function () { return Math.round(windowObj.innerHeight); } },
    availWidth: { enumerable: true, get: function () { return Math.round(windowObj.innerWidth); } },
    availHeight: { enumerable: true, get: function () { return Math.round(windowObj.innerHeight); } },
    colorDepth: { enumerable: true, get: function () { return 24; } },
    pixelDepth: { enumerable: true, get: function () { return 24; } },
    orientation: {
      enumerable: true,
      get: function () {
        const landscape = (windowObj.innerWidth || 0) >= (windowObj.innerHeight || 0);
        return {
          angle: 0,
          type: landscape ? 'landscape-primary' : 'portrait-primary',
          onchange: null,
          addEventListener: function () {},
          removeEventListener: function () {},
        };
      },
    },
  });

  // -------------------------------------------------------------------
  // window / global installation
  // -------------------------------------------------------------------

  const navigatorObj = {
    userAgent: __userAgent || '',
    language: 'en-US',
    languages: ['en-US'],
    platform: __platform || '',
    onLine: true,
    cookieEnabled: true,
    vendor: '',
    product: 'Gecko',
    appName: 'Netscape',
    appCodeName: 'Mozilla',
    appVersion: String(__userAgent || '').replace(/^Mozilla\//, ''),
    hardwareConcurrency: Number(__hardwareConcurrency) || 4,
    maxTouchPoints: 0,
    doNotTrack: null,
    webdriver: false,
  };

  function Window() {
    throw new TypeError('Illegal constructor');
  }
  Window.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(Window.prototype, 'constructor', {
    value: Window, writable: true, enumerable: false, configurable: true,
  });
  Object.setPrototypeOf(windowObj, Window.prototype);

  function windowAddEventListener(type, callback, options) {
    addListener(WINDOW_TARGET, String(type), callback, options);
  }

  function windowRemoveEventListener(type, callback, options) {
    removeListener(WINDOW_TARGET, String(type), callback, options);
  }

  function defineViewportGetter(prop, nativeName, transform) {
    Object.defineProperty(windowObj, prop, {
      enumerable: true,
      configurable: true,
      get: function () {
        const value = Number(__native[nativeName]());
        return isFinite(value) ? (transform ? transform(value) : value) : 0;
      },
    });
  }
  defineViewportGetter('innerWidth', 'viewportWidth');
  defineViewportGetter('innerHeight', 'viewportHeight');
  defineViewportGetter('outerWidth', 'viewportWidth');
  defineViewportGetter('outerHeight', 'viewportHeight');
  defineViewportGetter('devicePixelRatio', 'devicePixelRatio');
  defineViewportGetter('scrollX', 'scrollX');
  defineViewportGetter('scrollY', 'scrollY');
  defineViewportGetter('pageXOffset', 'scrollX');
  defineViewportGetter('pageYOffset', 'scrollY');

  function scrollCoordinates(args, relative) {
    let left;
    let top;
    if (args.length >= 2 && (typeof args[0] !== 'object' || args[0] === null)) {
      left = Number(args[0]);
      top = Number(args[1]);
    } else if (args[0] && typeof args[0] === 'object') {
      if (args[0].left !== undefined) left = Number(args[0].left);
      if (args[0].top !== undefined) top = Number(args[0].top);
    }
    if (relative) {
      __native.scrollBy(isFinite(left) ? left : 0, isFinite(top) ? top : 0);
      return;
    }
    const currentX = Number(__native.scrollX()) || 0;
    const currentY = Number(__native.scrollY()) || 0;
    __native.scrollTo(isFinite(left) ? left : currentX, isFinite(top) ? top : currentY);
  }
  windowObj.scrollTo = function (...args) {
    scrollCoordinates(args, false);
  };
  windowObj.scrollBy = function (...args) {
    scrollCoordinates(args, true);
  };
  windowObj.scroll = windowObj.scrollTo;

  windowObj.window = windowObj;
  windowObj.self = windowObj;
  windowObj.top = windowObj;
  windowObj.parent = windowObj;
  windowObj.frames = windowObj;
  windowObj.frameElement = null;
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
  windowObj.screen = screenObj;
  windowObj.performance = performanceObj;
  windowObj.crypto = cryptoObj;
  windowObj.fetch = fetchFn;
  windowObj.setTimeout = setTimeoutFn;
  windowObj.clearTimeout = clearTimerFn;
  windowObj.setInterval = setIntervalFn;
  windowObj.clearInterval = clearTimerFn;
  windowObj.requestAnimationFrame = requestAnimationFrameFn;
  windowObj.cancelAnimationFrame = clearTimerFn;
  windowObj.requestIdleCallback = requestIdleCallbackFn;
  windowObj.cancelIdleCallback = clearTimerFn;
  windowObj.queueMicrotask = queueMicrotaskFn;
  windowObj.addEventListener = windowAddEventListener;
  windowObj.removeEventListener = windowRemoveEventListener;
  windowObj.dispatchEvent = function (event) {
    return !dispatchEventObject(windowObj, event);
  };
  windowObj.matchMedia = function (query) {
    return new MediaQueryList(query);
  };
  windowObj.getComputedStyle = getComputedStyleFn;
  windowObj.getSelection = function () {
    return getSelectionInternal();
  };
  windowObj.atob = atobFn;
  windowObj.btoa = btoaFn;
  windowObj.__browser_resolve_module = function (base, specifier) {
    const resolved = __native.resolveModule(String(base), String(specifier));
    return resolved === undefined || resolved === null ? null : String(resolved);
  };

  windowObj.Event = Event;
  windowObj.CustomEvent = CustomEvent;
  windowObj.UIEvent = UIEvent;
  windowObj.MouseEvent = MouseEvent;
  windowObj.KeyboardEvent = KeyboardEvent;
  windowObj.ErrorEvent = ErrorEvent;
  windowObj.PromiseRejectionEvent = PromiseRejectionEvent;
  windowObj.MessageEvent = MessageEvent;
  windowObj.ProgressEvent = ProgressEvent;
  windowObj.EventTarget = EventTarget;
  windowObj.DOMException = DOMException;
  windowObj.Range = Range;
  windowObj.Selection = Selection;
  windowObj.MutationObserver = MutationObserver;
  windowObj.DOMRect = DOMRect;
  windowObj.DOMRectReadOnly = DOMRectReadOnly;
  windowObj.Node = Node;
  windowObj.Element = Element;
  windowObj.HTMLElement = HTMLElement;
  windowObj.Text = Text;
  windowObj.Document = Document;
  windowObj.DocumentFragment = DocumentFragment;
  windowObj.Image = Image;
  for (let i = 0; i < HTML_TAG_CONSTRUCTORS.length; i++) {
    const ctor = HTML_TAG_CONSTRUCTORS[i][1];
    if (ctor && ctor.name) windowObj[ctor.name] = ctor;
  }
  const EXTRA_ELEMENT_CONSTRUCTORS = [
    HTMLUnknownElement, HTMLMediaElement, HTMLSlotElement,
    SVGElement, SVGGraphicsElement, SVGSVGElement, SVGGElement,
    SVGPathElement, SVGTextElement, SVGImageElement, SVGGeometryElement,
    MathMLElement,
  ];
  for (let i = 0; i < EXTRA_ELEMENT_CONSTRUCTORS.length; i++) {
    const ctor = EXTRA_ELEMENT_CONSTRUCTORS[i];
    if (ctor && ctor.name) windowObj[ctor.name] = ctor;
  }
  windowObj.XMLHttpRequest = XMLHttpRequest;
  windowObj.MessageChannel = MessageChannel;
  windowObj.MessagePort = MessagePort;
  windowObj.URL = URL;
  windowObj.URLSearchParams = URLSearchParams;
  windowObj.TextEncoder = TextEncoder;
  windowObj.TextDecoder = TextDecoder;
  windowObj.Blob = Blob;
  windowObj.File = File;
  windowObj.FormData = FormData;
  windowObj.Headers = Headers;
  windowObj.Request = Request;
  windowObj.Response = Response;
  windowObj.AbortController = AbortController;
  windowObj.AbortSignal = AbortSignal;

  const windowHandlerNames = ['load', 'error', 'unhandledrejection', 'rejectionhandled', 'resize', 'scroll', 'message', 'pageshow', 'pagehide'];
  for (let i = 0; i < windowHandlerNames.length; i++) {
    if (!(windowHandlerNames[i] in windowObj)) windowObj['on' + windowHandlerNames[i]] = null;
  }
})(globalThis.__browser_native, globalThis.__browser_user_agent, globalThis.__browser_platform, globalThis.__browser_hardware_concurrency);
