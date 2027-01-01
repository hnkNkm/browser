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
  const customElementsRegistry = new Map();
  const customElementConstructors = new Map();
  const whenDefinedWaiters = new Map();
  const constructionStack = [];
  let customCandidateMap = null;
  const CUSTOM_ELEMENT_RESERVED = {
    'annotation-xml': true, 'color-profile': true, 'font-face': true,
    'font-face-src': true, 'font-face-uri': true, 'font-face-format': true,
    'font-face-name': true, 'missing-glyph': true,
  };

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

  function nodeKindOf(id) {
    if (typeof __native.nodeKind === 'function') return Number(__native.nodeKind(id));
    if (id === DOCUMENT_TARGET) return 9;
    return __native.isElement(id) ? 1 : 3;
  }

  function ownerDocumentIdOf(id) {
    if (typeof __native.ownerDocument === 'function') {
      const doc = Number(__native.ownerDocument(id));
      if (doc >= 0) return doc;
    }
    if (id === DOCUMENT_TARGET) return DOCUMENT_TARGET;
    return DOCUMENT_TARGET;
  }

  function wrapNode(id) {
    if (typeof id !== 'number' || id < 0) return null;
    const key = Math.floor(id);
    if (key === DOCUMENT_TARGET) return documentObj;
    let node = nodeCache.get(key);
    if (node === undefined) {
      const kind = nodeKindOf(key);
      let proto = NODE_PROTO;
      if (kind === 9) {
        proto = Document.prototype;
      } else if (kind === 11) {
        proto = isShadowRootId(key) ? ShadowRoot.prototype : DocumentFragment.prototype;
      } else if (kind === 1) {
        const ns = __native.namespaceURI(key);
        if (ns !== undefined && ns !== null && ns !== 'http://www.w3.org/1999/xhtml') {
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
          const def = customElementsRegistry.get(lower);
          if (def && __native.isDefined && __native.isDefined(key)) {
            proto = def.ctor.prototype;
          } else {
            proto = HTML_TAG_PROTOTYPES[lower] || HTMLElement.prototype;
          }
        }
      } else if (kind === 3) {
        proto = Text.prototype;
      } else if (kind === 4) {
        proto = CDATASection.prototype;
      } else if (kind === 7) {
        proto = ProcessingInstruction.prototype;
      } else if (kind === 8) {
        proto = Comment.prototype;
      } else if (kind === 10) {
        proto = DocumentType.prototype;
      }
      node = Object.create(proto);
      defineHidden(node, '__nodeId', key, false);
      if (kind === 1 && proto === HTMLFormElement.prototype) {
        const raw = node;
        node = new Proxy(raw, {
          get(target, prop, receiver) {
            if (typeof prop === 'string' && !(prop in target)) {
              const named = formNamedControl(receiver, prop);
              if (named) return named;
            }
            return Reflect.get(target, prop, receiver);
          },
          has(target, prop) {
            if (typeof prop === 'string' && !(prop in target)) {
              if (formNamedControl(raw, prop)) return true;
            }
            return Reflect.has(target, prop);
          },
        });
      }
      nodeCache.set(key, node);
      if (kind === 1 && customCandidateMap) addCustomCandidate(key);
    }
    return node;
  }

  function purgeSubtree(rootId) {
    const stack = __native.childNodes(rootId).slice();
    if (typeof __native.templateContent === 'function') {
      const tc = Number(__native.templateContent(rootId));
      if (tc >= 0) {
        const kids = __native.childNodes(tc);
        for (let i = 0; i < kids.length; i++) stack.push(kids[i]);
      }
    }
    const shadowId = shadowRootOfId(rootId);
    if (shadowId >= 0) {
      const kids = __native.childNodes(shadowId);
      for (let i = 0; i < kids.length; i++) stack.push(kids[i]);
    }
    let guard = 0;
    while (stack.length > 0 && guard++ < 200000) {
      const id = stack.pop();
      listeners.delete(id);
      const cached = nodeCache.get(id);
      if (cached) fragmentOf.delete(cached);
      nodeCache.delete(id);
      const kids = __native.childNodes(id);
      for (let i = 0; i < kids.length; i++) stack.push(kids[i]);
      if (typeof __native.templateContent === 'function') {
        const tc = Number(__native.templateContent(id));
        if (tc >= 0) {
          const tkids = __native.childNodes(tc);
          for (let i = 0; i < tkids.length; i++) stack.push(tkids[i]);
        }
      }
      const shadow = shadowRootOfId(id);
      if (shadow >= 0) {
        const skids = __native.childNodes(shadow);
        for (let i = 0; i < skids.length; i++) stack.push(skids[i]);
      }
    }
  }

  function isConnectedId(id) {
    if (typeof __native.isConnected === 'function') {
      return !!__native.isConnected(id);
    }
    let cur = id;
    let guard = 0;
    while (cur >= 0 && guard++ < 200000) {
      if (cur === DOCUMENT_TARGET) return true;
      cur = __native.parentNode(cur);
    }
    return false;
  }

  function isShadowRootId(id) {
    return typeof __native.isShadowRoot === 'function' && !!__native.isShadowRoot(id);
  }

  function shadowRootOfId(id) {
    if (typeof __native.shadowRootOf === 'function') {
      const root = Number(__native.shadowRootOf(id));
      return root >= 0 ? root : -1;
    }
    if (typeof __native.shadowRoot === 'function') {
      const root = Number(__native.shadowRoot(id));
      return root >= 0 ? root : -1;
    }
    return -1;
  }

  function shadowHostId(rootId) {
    if (typeof __native.shadowHost === 'function') {
      const host = Number(__native.shadowHost(rootId));
      return host >= 0 ? host : -1;
    }
    return -1;
  }

  function assignedSlotId(id) {
    if (typeof __native.assignedSlot === 'function') {
      const slot = Number(__native.assignedSlot(id));
      return slot >= 0 ? slot : -1;
    }
    return -1;
  }

  function treeRootId(id) {
    if (typeof __native.treeRoot === 'function') {
      const root = Number(__native.treeRoot(id));
      if (root >= 0) return root;
    }
    let cur = id;
    let guard = 0;
    while (cur >= 0 && guard++ < 200000) {
      const parent = Number(__native.parentNode(cur));
      if (parent < 0 || parent === cur) break;
      cur = parent;
    }
    return cur;
  }

  // -------------------------------------------------------------------
  // Custom elements + attribute mutation helpers
  // -------------------------------------------------------------------

  function isHtmlElementId(id) {
    if (!__native.isElement(id)) return false;
    const ns = __native.namespaceURI(id);
    return ns === undefined || ns === null || ns === 'http://www.w3.org/1999/xhtml';
  }

  function tagLowerOf(id) {
    const t = __native.tagName(id);
    return t === undefined || t === null ? '' : String(t).toLowerCase();
  }

  function isValidCustomElementName(name) {
    const s = String(name);
    if (!/^[a-z][a-z0-9._-]*-[a-z0-9._-]*$/.test(s)) return false;
    if (CUSTOM_ELEMENT_RESERVED[s]) return false;
    return true;
  }

  function addCustomCandidate(id) {
    if (!customCandidateMap) return;
    if (!isHtmlElementId(id)) return;
    const tag = tagLowerOf(id);
    if (tag.indexOf('-') < 0) return;
    let list = customCandidateMap.get(tag);
    if (!list) {
      list = [];
      customCandidateMap.set(tag, list);
    }
    if (list.indexOf(id) < 0) list.push(id);
  }

  function ensureCustomCandidateMap() {
    if (customCandidateMap) return;
    customCandidateMap = new Map();
    const all = __native.getElementsByTagName('*');
    for (let i = 0; i < all.length; i++) addCustomCandidate(all[i]);
    if (typeof __native.shadowRoots === 'function') {
      const roots = __native.shadowRoots();
      for (let r = 0; r < roots.length; r++) {
        const shadow = Number(roots[r]);
        if (shadow < 0) continue;
        const shadowElements = typeof __native.getElementsByTagNameIn === 'function'
          ? __native.getElementsByTagNameIn(shadow, '*')
          : [];
        for (let i = 0; i < shadowElements.length; i++) addCustomCandidate(shadowElements[i]);
      }
    }
  }

  function customDefForElement(id) {
    if (!isHtmlElementId(id)) return null;
    const tag = tagLowerOf(id);
    if (tag.indexOf('-') < 0) return null;
    return customElementsRegistry.get(tag) || null;
  }

  function callAttributeChanged(id, name, oldValue, newValue) {
    const wrapper = nodeCache.get(id);
    if (!wrapper || wrapper.__ceState !== 'defined') return;
    const def = customDefForElement(id);
    if (!def) return;
    const lname = isHtmlElementId(id) ? String(name).toLowerCase() : String(name);
    if (def.observed.indexOf(lname) < 0) return;
    const fn = wrapper.attributeChangedCallback;
    if (typeof fn === 'function') {
      try {
        fn.call(wrapper, lname, oldValue === undefined ? null : oldValue, newValue === undefined ? null : newValue, null);
      } catch (err) {
        reportListenerError(err);
      }
    }
  }

  function setAttributeById(id, name, value) {
    const key = String(name);
    const old = attrOrNull(__native.getAttribute(id, key));
    const next = String(value);
    __native.setAttribute(id, key, next);
    notifyAttributeMutation(id, key, old);
    callAttributeChanged(id, key, old, next);
    maybeScheduleSlotRefreshForKey(id, key);
  }

  function removeAttributeById(id, name) {
    const key = String(name);
    const old = attrOrNull(__native.getAttribute(id, key));
    if (old === null) return;
    __native.removeAttribute(id, key);
    notifyAttributeMutation(id, key, old);
    callAttributeChanged(id, key, old, null);
    maybeScheduleSlotRefreshForKey(id, key);
  }

  // -------------------------------------------------------------------
  // Namespaced attributes (approximate: the arena DOM stores qualified
  // names without per-attribute namespace URIs). xlink/xml/xmlns prefixes
  // are derived from the namespace URI so common SVG/XML calls work.
  // -------------------------------------------------------------------
  function namespacePrefixFor(namespace) {
    const ns = namespace === undefined || namespace === null ? '' : String(namespace);
    if (ns === 'http://www.w3.org/1999/xlink') return 'xlink';
    if (ns === 'http://www.w3.org/XML/1998/namespace') return 'xml';
    if (ns === 'http://www.w3.org/2000/xmlns/') return 'xmlns';
    return '';
  }

  function namespaceLocalName(qualifiedName) {
    const q = String(qualifiedName);
    const idx = q.indexOf(':');
    return idx >= 0 ? q.slice(idx + 1) : q;
  }

  function namespaceCandidateNames(namespace, localName) {
    const local = String(localName);
    const prefix = namespacePrefixFor(namespace);
    return prefix ? [local, prefix + ':' + local] : [local];
  }

  function walkElements(rootId, includeSelf, visit) {
    const stack = [];
    if (includeSelf) stack.push(rootId);
    else {
      const kids = __native.childNodes(rootId);
      for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
    }
    let guard = 0;
    while (stack.length > 0 && guard++ < 200000) {
      const id = stack.pop();
      if (__native.isElement(id)) {
        visit(id);
        const shadow = shadowRootOfId(id);
        if (shadow >= 0) {
          const skids = __native.childNodes(shadow);
          for (let i = skids.length - 1; i >= 0; i--) stack.push(skids[i]);
        }
      }
      const kids = __native.childNodes(id);
      for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
    }
  }

  function callConnectedById(id, wrapper) {
    if (!wrapper) wrapper = nodeCache.get(id);
    if (!wrapper || wrapper.__ceState !== 'defined') return;
    if (wrapper.__ceConnected === true) return;
    wrapper.__ceConnected = true;
    const fn = wrapper.connectedCallback;
    if (typeof fn === 'function') {
      try {
        fn.call(wrapper);
      } catch (err) {
        reportListenerError(err);
      }
    }
  }

  function callDisconnectedById(id, wrapper) {
    if (!wrapper) wrapper = nodeCache.get(id);
    if (!wrapper || wrapper.__ceConnected !== true) return;
    wrapper.__ceConnected = false;
    const fn = wrapper.disconnectedCallback;
    if (typeof fn === 'function') {
      try {
        fn.call(wrapper);
      } catch (err) {
        reportListenerError(err);
      }
    }
  }

  function upgradeElementById(id) {
    if (!isHtmlElementId(id)) return false;
    if (__native.isDefined && __native.isDefined(id)) {
      const existing = nodeCache.get(id);
      if (existing) {
        if (!existing.__ceState) existing.__ceState = 'defined';
        return true;
      }
      return true;
    }
    const def = customDefForElement(id);
    if (!def) return false;
    let wrapper = nodeCache.get(id);
    if (wrapper) {
      if (wrapper.__ceState === 'defined' || wrapper.__ceState === 'failed' || wrapper.__ceState === 'constructing') {
        return wrapper.__ceState === 'defined';
      }
      Object.setPrototypeOf(wrapper, def.ctor.prototype);
    } else {
      wrapper = Object.create(def.ctor.prototype);
      defineHidden(wrapper, '__nodeId', id, false);
      nodeCache.set(id, wrapper);
    }
    wrapper.__ceState = 'constructing';
    constructionStack.push(wrapper);
    let failed = false;
    try {
      new def.ctor();
    } catch (err) {
      failed = true;
      wrapper.__ceState = 'failed';
      reportListenerError(err);
    } finally {
      if (constructionStack.length > 0 && constructionStack[constructionStack.length - 1] === wrapper) {
        constructionStack.pop();
      } else {
        const idx = constructionStack.lastIndexOf(wrapper);
        if (idx >= 0) constructionStack.splice(idx, 1);
      }
    }
    if (failed) return false;
    wrapper.__ceState = 'defined';
    if (__native.markDefined) __native.markDefined(id);
    const names = __native.getAttributeNames(id);
    for (let i = 0; i < names.length; i++) {
      const name = String(names[i]);
      if (def.observed.indexOf(name) >= 0) {
        const value = attrOrNull(__native.getAttribute(id, name));
        callAttributeChanged(id, name, null, value);
      }
    }
    if (isConnectedId(id)) callConnectedById(id, wrapper);
    return true;
  }

  function upgradeSubtree(rootId) {
    const ids = [];
    walkElements(rootId, true, function (id) {
      addCustomCandidate(id);
      if (!isHtmlElementId(id)) return;
      if (tagLowerOf(id).indexOf('-') < 0) return;
      if (__native.isDefined && __native.isDefined(id)) return;
      ids.push(id);
    });
    for (let i = 0; i < ids.length; i++) {
      if (customDefForElement(ids[i])) upgradeElementById(ids[i]);
    }
  }

  function connectSubtree(rootId) {
    if (!isConnectedId(rootId)) return;
    const ids = [];
    walkElements(rootId, true, function (id) {
      addCustomCandidate(id);
      if (!isHtmlElementId(id)) return;
      if (tagLowerOf(id).indexOf('-') < 0) return;
      ids.push(id);
    });
    for (let i = 0; i < ids.length; i++) {
      const id = ids[i];
      if (!(__native.isDefined && __native.isDefined(id))) {
        if (!customDefForElement(id)) continue;
        if (!upgradeElementById(id)) continue;
      }
      const wrapper = wrapNode(id);
      if (wrapper && wrapper.__ceState !== 'defined') wrapper.__ceState = 'defined';
      if (isConnectedId(id)) callConnectedById(id, wrapper);
    }
  }

  function disconnectSubtree(rootId) {
    const ids = [];
    walkElements(rootId, true, function (id) {
      if (!isHtmlElementId(id)) return;
      if (tagLowerOf(id).indexOf('-') < 0) return;
      if (nodeCache.has(id)) ids.push(id);
    });
    for (let i = 0; i < ids.length; i++) {
      const wrapper = nodeCache.get(ids[i]);
      if (wrapper) callDisconnectedById(ids[i], wrapper);
    }
  }

  function onNodeInserted(parentId, childId) {
    if (customCandidateMap !== null || customElementsRegistry.size > 0) {
      walkElements(childId, true, function (id) { addCustomCandidate(id); });
      if (isConnectedId(parentId)) connectSubtree(childId);
    }
    scheduleSlotRefresh();
  }

  function onNodeRemoving(parentId, childId) {
    if (isConnectedId(parentId)) disconnectSubtree(childId);
    scheduleSlotRefresh();
  }

  const slotAssignmentState = new Map();
  let slotRefreshScheduled = false;

  function maybeScheduleSlotRefreshForKey(id, name) {
    const key = String(name).toLowerCase();
    if (key === 'slot') {
      scheduleSlotRefresh();
      return;
    }
    if (key === 'name' && isHtmlElementId(id) && tagLowerOf(id) === 'slot') {
      scheduleSlotRefresh();
    }
  }

  function scheduleSlotRefresh() {
    if (slotRefreshScheduled) return;
    if (typeof __native.shadowRoots !== 'function') return;
    slotRefreshScheduled = true;
    Promise.resolve().then(function () {
      slotRefreshScheduled = false;
      refreshSlotAssignments();
    });
  }

  function queueSlotChange(slotId) {
    const event = new Event('slotchange', { bubbles: true, cancelable: false });
    event.isTrusted = true;
    dispatchEventObject(slotId, event, true);
  }

  function refreshSlotAssignments() {
    if (typeof __native.shadowRoots !== 'function') return;
    const roots = __native.shadowRoots();
    for (let r = 0; r < roots.length; r++) {
      const rootId = Number(roots[r]);
      if (rootId < 0 || !isConnectedId(rootId)) continue;
      const stack = __native.childNodes(rootId).slice();
      let guard = 0;
      while (stack.length > 0 && guard++ < 200000) {
        const id = stack.pop();
        if (isHtmlElementId(id) && tagLowerOf(id) === 'slot' && treeRootId(id) === rootId) {
          const current = __native.assignedNodes ? __native.assignedNodes(id).map(Number) : [];
          const prev = slotAssignmentState.get(id);
          if (prev === undefined) {
            slotAssignmentState.set(id, current);
            if (current.length > 0) queueSlotChange(id);
          } else if (prev.length !== current.length || prev.some(function (v, i) { return v !== current[i]; })) {
            slotAssignmentState.set(id, current);
            queueSlotChange(id);
          }
        }
        const kids = __native.childNodes(id);
        for (let i = kids.length - 1; i >= 0; i--) stack.push(kids[i]);
      }
    }
  }

  function collectSlotAssignedIds(slotId, flatten, depth, out) {
    if (depth > 64) return;
    const raw = typeof __native.assignedNodes === 'function'
      ? __native.assignedNodes(slotId).map(Number)
      : [];
    if (raw.length === 0) {
      if (!flatten) return;
      const kids = __native.childNodes(slotId);
      for (let i = 0; i < kids.length; i++) {
        const id = kids[i];
        if (isHtmlElementId(id) && tagLowerOf(id) === 'slot') {
          collectSlotAssignedIds(id, true, depth + 1, out);
        } else {
          out.push(id);
        }
      }
      return;
    }
    for (let i = 0; i < raw.length; i++) {
      const id = raw[i];
      if (flatten && isHtmlElementId(id) && tagLowerOf(id) === 'slot') {
        collectSlotAssignedIds(id, true, depth + 1, out);
      } else {
        out.push(id);
      }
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
    const old = __native.getClassList(id);
    const next = out.join(' ');
    const oldText = old === undefined || old === null ? '' : String(old);
    if (oldText === next) return;
    if (out.length === 0) {
      __native.removeAttribute(id, 'class');
      notifyAttributeMutation(id, 'class', old === undefined ? null : old);
      callAttributeChanged(id, 'class', old === undefined ? null : old, null);
    } else {
      __native.setAttribute(id, 'class', next);
      notifyAttributeMutation(id, 'class', old === undefined ? null : old);
      callAttributeChanged(id, 'class', old === undefined ? null : old, next);
    }
  }

  function validateDomToken(token, method) {
    if (typeof token !== 'string') {
      throw new TypeError("Failed to execute '" + method + "' on 'DOMTokenList': The token provided must be a string.");
    }
    if (token === '') {
      throw new DOMException("Failed to execute '" + method + "' on 'DOMTokenList': The token provided must not be empty.", 'SyntaxError');
    }
    if (/[\t\n\f\r ]/.test(token)) {
      throw new DOMException("Failed to execute '" + method + "' on 'DOMTokenList': The token provided contains HTML space characters.", 'InvalidCharacterError');
    }
    return token;
  }

  function makeClassList(id) {
    const list = {
      add(...tokens) {
        const values = tokens.map(function (t) { return validateDomToken(String(t), 'add'); });
        const cur = readClasses(id);
        for (let i = 0; i < values.length; i++) {
          if (cur.indexOf(values[i]) < 0) cur.push(values[i]);
        }
        writeClasses(id, cur);
      },
      remove(...tokens) {
        const values = tokens.map(function (t) { return validateDomToken(String(t), 'remove'); });
        const cur = readClasses(id).filter(function (t) { return values.indexOf(t) < 0; });
        writeClasses(id, cur);
      },
      contains(token) {
        const t = validateDomToken(String(token), 'contains');
        return readClasses(id).indexOf(t) >= 0;
      },
      toggle(token, force) {
        const t = validateDomToken(String(token), 'toggle');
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
        const oldValue = validateDomToken(String(oldToken), 'replace');
        const newValue = validateDomToken(String(newToken), 'replace');
        const cur = readClasses(id);
        const idx = cur.indexOf(oldValue);
        if (idx < 0) return false;
        if (cur.indexOf(newValue) < 0) cur[idx] = newValue;
        else cur.splice(idx, 1);
        writeClasses(id, cur);
        return true;
      },
      item(index) {
        const cur = readClasses(id);
        const i = Number(index) || 0;
        return i >= 0 && i < cur.length ? cur[i] : null;
      },
      get length() {
        return readClasses(id).length;
      },
      get value() {
        return readClasses(id).join(' ');
      },
      set value(value) {
        writeClasses(id, String(value).split(/\s+/).filter(Boolean));
      },
      toString() {
        return readClasses(id).join(' ');
      },
      forEach(cb, thisArg) {
        const cur = readClasses(id);
        for (let i = 0; i < cur.length; i++) cb.call(thisArg, cur[i], i, list);
      },
      supports(token) {
        validateDomToken(String(token), 'supports');
        return true;
      },
      keys() {
        return readClasses(id).keys();
      },
      values() {
        return readClasses(id).values();
      },
      entries() {
        return readClasses(id).entries();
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
        const oldStyle = attrOrNull(__native.getAttribute(id, 'style'));
        __native.setStyle(id, String(name), asString(value));
        const nowStyle = attrOrNull(__native.getAttribute(id, 'style'));
        if (oldStyle !== nowStyle) {
          notifyAttributeMutation(id, 'style', oldStyle);
          callAttributeChanged(id, 'style', oldStyle, nowStyle);
        }
      },
      removeProperty(name) {
        const key = String(name);
        const old = base.getPropertyValue(key);
        const oldStyle = attrOrNull(__native.getAttribute(id, 'style'));
        __native.setStyle(id, key, '');
        const nowStyle = attrOrNull(__native.getAttribute(id, 'style'));
        if (oldStyle !== nowStyle) {
          notifyAttributeMutation(id, 'style', oldStyle);
          callAttributeChanged(id, 'style', oldStyle, nowStyle);
        }
        return old;
      },
      get cssText() {
        return attrOrNull(__native.getAttribute(id, 'style')) || '';
      },
      set cssText(value) {
        setAttributeById(id, 'style', asString(value));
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

  function makeComputedStyle(id, pseudo) {
    const base = {
      getPropertyValue(name) {
        if (name === undefined || name === null) return '';
        const value = __native.computedStyle(id, pseudo || '', String(name));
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

  function getComputedStyleFn(element, pseudoElement) {
    if (!element || typeof element !== 'object' || typeof element.__nodeId !== 'number' ||
        element.__nodeId < 0 || element.nodeType !== 1) {
      throw new TypeError("Failed to execute 'getComputedStyle' on 'Window': parameter 1 is not of type 'Element'.");
    }
    if (element.__remote === true) {
      return makeRemoteComputedStyle(element.__frameId, element.__nodeId);
    }
    let pseudo = '';
    if (pseudoElement !== undefined && pseudoElement !== null) {
      const raw = String(pseudoElement).trim().toLowerCase();
      if (raw === '::before' || raw === ':before') pseudo = '::before';
      else if (raw === '::after' || raw === ':after') pseudo = '::after';
      else pseudo = raw;
    }
    return makeComputedStyle(element.__nodeId, pseudo);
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
        setAttributeById(id, dataAttr(prop), asString(value));
        return true;
      },
      deleteProperty(target, prop) {
        if (typeof prop === 'string') removeAttributeById(id, dataAttr(prop));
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
      if (!this._path) return [];
      const path = this._path;
      if (typeof __native.shadowRootMode !== 'function') return path.slice();
      let currentId = -1;
      const ct = this.currentTarget;
      if (ct === windowObj) currentId = WINDOW_TARGET;
      else if (ct && typeof ct.__nodeId === 'number') currentId = ct.__nodeId;
      const insideClosed = function (rootId) {
        let id = currentId;
        let guard = 0;
        while (id >= 0 && guard++ < 200000) {
          if (id === rootId) return true;
          if (isShadowRootId(id)) {
            const host = shadowHostId(id);
            if (host < 0) return false;
            id = host;
            continue;
          }
          const parent = Number(__native.parentNode(id));
          if (parent < 0 || parent === id) return false;
          id = parent;
        }
        return false;
      };
      const out = [];
      for (let i = 0; i < path.length; i++) {
        const entry = path[i];
        const id = entry && typeof entry.__nodeId === 'number' ? entry.__nodeId : -1;
        if (id >= 0) {
          const root = treeRootId(id);
          if (isShadowRootId(root) && __native.shadowRootMode(root) === 'closed' &&
              !insideClosed(root)) {
            continue;
          }
        }
        out.push(entry);
      }
      return out;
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

  class FocusEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.relatedTarget = opts.relatedTarget === undefined ? null : opts.relatedTarget;
    }
  }

  class PointerEvent extends MouseEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.pointerId = opts.pointerId === undefined ? 0 : Number(opts.pointerId) || 0;
      this.width = opts.width === undefined ? 1 : Number(opts.width) || 0;
      this.height = opts.height === undefined ? 1 : Number(opts.height) || 0;
      this.pressure = opts.pressure === undefined ? 0 : Number(opts.pressure) || 0;
      this.tangentialPressure = opts.tangentialPressure === undefined ? 0 : Number(opts.tangentialPressure) || 0;
      this.tiltX = opts.tiltX === undefined ? 0 : Number(opts.tiltX) || 0;
      this.tiltY = opts.tiltY === undefined ? 0 : Number(opts.tiltY) || 0;
      this.twist = opts.twist === undefined ? 0 : Number(opts.twist) || 0;
      this.pointerType = opts.pointerType === undefined ? '' : String(opts.pointerType);
      this.isPrimary = !!opts.isPrimary;
    }
  }

  class WheelEvent extends MouseEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.deltaX = opts.deltaX === undefined ? 0 : Number(opts.deltaX) || 0;
      this.deltaY = opts.deltaY === undefined ? 0 : Number(opts.deltaY) || 0;
      this.deltaZ = opts.deltaZ === undefined ? 0 : Number(opts.deltaZ) || 0;
      this.deltaMode = opts.deltaMode === undefined ? 0 : Number(opts.deltaMode) || 0;
    }
  }
  WheelEvent.DOM_DELTA_PIXEL = 0;
  WheelEvent.DOM_DELTA_LINE = 1;
  WheelEvent.DOM_DELTA_PAGE = 2;

  class InputEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.data = opts.data === undefined ? null : opts.data;
      this.isComposing = !!opts.isComposing;
      this.inputType = opts.inputType === undefined ? '' : String(opts.inputType);
    }
  }

  class ClipboardEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.clipboardData = opts.clipboardData === undefined ? null : opts.clipboardData;
    }
  }

  class DragEvent extends MouseEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.dataTransfer = opts.dataTransfer === undefined ? null : opts.dataTransfer;
    }
  }

  class TouchEvent extends UIEvent {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.touches = Array.isArray(opts.touches) ? opts.touches.slice() : [];
      this.targetTouches = Array.isArray(opts.targetTouches) ? opts.targetTouches.slice() : [];
      this.changedTouches = Array.isArray(opts.changedTouches) ? opts.changedTouches.slice() : [];
      this.altKey = !!opts.altKey;
      this.ctrlKey = !!opts.ctrlKey;
      this.shiftKey = !!opts.shiftKey;
      this.metaKey = !!opts.metaKey;
    }
  }

  class AnimationEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.animationName = opts.animationName === undefined ? '' : String(opts.animationName);
      this.elapsedTime = opts.elapsedTime === undefined ? 0 : Number(opts.elapsedTime) || 0;
      this.pseudoElement = opts.pseudoElement === undefined ? '' : String(opts.pseudoElement);
    }
  }

  class TransitionEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.propertyName = opts.propertyName === undefined ? '' : String(opts.propertyName);
      this.elapsedTime = opts.elapsedTime === undefined ? 0 : Number(opts.elapsedTime) || 0;
      this.pseudoElement = opts.pseudoElement === undefined ? '' : String(opts.pseudoElement);
    }
  }

  class SubmitEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.submitter = opts.submitter === undefined ? null : opts.submitter;
    }
  }

  class PopStateEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.state = opts.state === undefined ? null : opts.state;
    }
  }

  class HashChangeEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.oldURL = opts.oldURL === undefined ? '' : String(opts.oldURL);
      this.newURL = opts.newURL === undefined ? '' : String(opts.newURL);
    }
  }

  class StorageEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.key = opts.key === undefined ? null : opts.key;
      this.oldValue = opts.oldValue === undefined ? null : opts.oldValue;
      this.newValue = opts.newValue === undefined ? null : opts.newValue;
      this.url = opts.url === undefined ? '' : String(opts.url);
      this.storageArea = opts.storageArea === undefined ? null : opts.storageArea;
    }
  }

  class BeforeUnloadEvent extends Event {
    constructor(type, init) {
      super(type, init);
      this.returnValue = '';
    }
  }

  class PageTransitionEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.persisted = !!opts.persisted;
    }
  }

  class MediaQueryListEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.media = opts.media === undefined ? '' : String(opts.media);
      this.matches = !!opts.matches;
    }
  }

  class SecurityPolicyViolationEvent extends Event {
    constructor(type, init) {
      super(type, init);
      const opts = init && typeof init === 'object' ? init : {};
      this.documentURI = opts.documentURI === undefined ? '' : String(opts.documentURI);
      this.referrer = opts.referrer === undefined ? '' : String(opts.referrer);
      this.blockedURI = opts.blockedURI === undefined ? '' : String(opts.blockedURI);
      this.violatedDirective = opts.violatedDirective === undefined ? '' : String(opts.violatedDirective);
      this.effectiveDirective = opts.effectiveDirective === undefined ? '' : String(opts.effectiveDirective);
      this.originalPolicy = opts.originalPolicy === undefined ? '' : String(opts.originalPolicy);
      this.disposition = opts.disposition === undefined ? 'enforce' : String(opts.disposition);
      this.statusCode = opts.statusCode === undefined ? 0 : Number(opts.statusCode) || 0;
      this.sample = opts.sample === undefined ? '' : String(opts.sample);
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

  // Minimal Web Animations API. YouTube's ripple feedback constructs
  // KeyframeEffect/Animation objects on click; keep them as inert objects so
  // visual feedback code runs without errors (no animation timeline is
  // rendered yet).
  class KeyframeEffect {
    constructor(target, keyframes, options) {
      this.target = target || null;
      this._keyframes = keyframes;
      this._options = options;
      this.pseudoElement = null;
      this.composite = 'replace';
    }
    getTiming() {
      if (this._options && typeof this._options === 'object') return { ...this._options };
      return { duration: Number(this._options) || 0 };
    }
    getComputedTiming() {
      const timing = this.getTiming();
      return {
        duration: Number(timing.duration) || 0,
        delay: Number(timing.delay) || 0,
        endTime: (Number(timing.delay) || 0) + (Number(timing.duration) || 0),
        activeDuration: Number(timing.duration) || 0,
        iterations: timing.iterations === undefined ? 1 : Number(timing.iterations) || 0,
        progress: 0,
        currentIteration: 0,
      };
    }
    updateTiming() {}
  }

  class Animation extends EventTarget {
    constructor(effect, timeline) {
      super();
      this.effect = effect || null;
      this.timeline = timeline || null;
      this.playState = 'idle';
      this.currentTime = 0;
      this.startTime = null;
      this.playbackRate = 1;
      this.pending = false;
      this.onfinish = null;
      this.oncancel = null;
      this.onremove = null;
      this.id = '';
    }
    play() { this.playState = 'running'; return this; }
    pause() { this.playState = 'paused'; }
    cancel() { this.playState = 'idle'; this.currentTime = 0; }
    finish() { this.playState = 'finished'; }
    reverse() { return this; }
    updatePlaybackRate(rate) { this.playbackRate = Number(rate) || 1; }
    commitStyles() {}
    persist() {}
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

  function eventPath(targetId, composed) {
    const path = [];
    let cur = targetId;
    let guard = 0;
    const firstRoot = treeRootId(targetId);
    while (cur >= 0 && guard++ < 200000) {
      path.push(cur);
      if (isShadowRootId(cur)) {
        if (!composed && firstRoot === cur) break;
        const host = shadowHostId(cur);
        if (host < 0) break;
        cur = host;
        continue;
      }
      const slot = assignedSlotId(cur);
      if (slot >= 0 && slot !== cur) {
        cur = slot;
        continue;
      }
      const parent = Number(__native.eventParent(cur));
      if (parent < 0 || parent === cur) break;
      cur = parent;
    }
    const last = path[path.length - 1];
    if (DOCUMENT_TARGET >= 0 && last !== DOCUMENT_TARGET && Number(__native.parentNode(last)) === DOCUMENT_TARGET) {
      path.push(DOCUMENT_TARGET);
    }
    return path;
  }

  function retargetId(targetId, currentKey) {
    if (typeof targetId !== 'number' || targetId < 0) return targetId;
    let current = targetId;
    let guard = 0;
    while (guard++ < 100) {
      const root = treeRootId(current);
      if (!isShadowRootId(root)) break;
      if (typeof currentKey === 'number' && currentKey >= 0) {
        if (currentKey === root) break;
        if (treeRootId(currentKey) === root) break;
      }
      const host = shadowHostId(root);
      if (host < 0) break;
      current = host;
    }
    return current;
  }

  function wrapKey(key) {
    if (key === WINDOW_TARGET) return windowObj;
    if (key === DOCUMENT_TARGET) return documentObj;
    if (typeof key === 'number') return wrapNode(key);
    return key;
  }

  function reportListenerError(error) {
    try {
      reportErrorEvent(error, null);
      return;
    } catch (_e) {
      // fall through to minimal logging
    }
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

  function legacyKeyboardKeyCode(key, code) {
    const k = String(key === undefined || key === null ? '' : key);
    const c = String(code === undefined || code === null ? '' : code);
    if (k.length === 1) {
      const upper = k.toUpperCase();
      if (upper >= 'A' && upper <= 'Z') return upper.charCodeAt(0);
      if (upper >= '0' && upper <= '9') return upper.charCodeAt(0);
    }
    if (c.length === 4 && c.startsWith('Key')) return c.charCodeAt(3);
    if (c.length === 6 && c.startsWith('Digit')) return c.charCodeAt(5);
    switch (k) {
      case 'Enter': return 13;
      case 'Backspace': return 8;
      case 'Tab': return 9;
      case 'Escape': case 'Esc': return 27;
      case ' ': case 'Spacebar': return 32;
      case 'PageUp': return 33;
      case 'PageDown': return 34;
      case 'End': return 35;
      case 'Home': return 36;
      case 'ArrowLeft': case 'Left': return 37;
      case 'ArrowUp': case 'Up': return 38;
      case 'ArrowRight': case 'Right': return 39;
      case 'ArrowDown': case 'Down': return 40;
      case 'Delete': case 'Del': return 46;
      default: break;
    }
    switch (c) {
      case 'Enter': case 'NumpadEnter': return 13;
      case 'Space': return 32;
      case 'Escape': return 27;
      case 'Backspace': return 8;
      case 'Tab': return 9;
      case 'PageUp': return 33;
      case 'PageDown': return 34;
      case 'End': return 35;
      case 'Home': return 36;
      case 'ArrowLeft': return 37;
      case 'ArrowUp': return 38;
      case 'ArrowRight': return 39;
      case 'ArrowDown': return 40;
      case 'Delete': return 46;
      default: return 0;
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
      const keyCode = legacyKeyboardKeyCode(k.key, k.code);
      return new KeyboardEvent(type, {
        bubbles: !!bubbles,
        cancelable: !!cancelable,
        key: k.key === undefined || k.key === null ? '' : String(k.key),
        code: k.code === undefined || k.code === null ? '' : String(k.code),
        keyCode: keyCode,
        which: keyCode,
        shiftKey: !!k.shiftKey,
        ctrlKey: !!k.ctrlKey,
        altKey: !!k.altKey,
        metaKey: !!k.metaKey,
      });
    }
    if (String(type) === 'popstate') {
      historyStateCache = undefined;
      const event = new Event('popstate', { bubbles: !!bubbles, cancelable: false });
      try {
        event.state = parseNativeHistoryState();
      } catch (_e) {
        event.state = null;
      }
      return event;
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
    let retargetTarget = null;
    if (domId === WINDOW_TARGET) {
      path = [WINDOW_TARGET];
      targetWrap = windowObj;
    } else if (domId !== null) {
      if (domId === DOCUMENT_TARGET) {
        path = [DOCUMENT_TARGET];
        connected = true;
        targetWrap = documentObj;
        retargetTarget = DOCUMENT_TARGET;
      } else {
        path = eventPath(domId, !!event.composed);
        connected = path.indexOf(DOCUMENT_TARGET) >= 0;
        targetWrap = wrapNode(domId);
        retargetTarget = domId;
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
      if (retargetTarget !== null) {
        const seenTarget = retargetId(retargetTarget, key);
        event.target = seenTarget >= 0 ? wrapNode(seenTarget) : targetWrap;
        event.srcElement = event.target;
      } else {
        event.target = targetWrap;
        event.srcElement = targetWrap;
      }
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
            let ret;
            if (handlerTarget === windowObj && event.type === 'error' &&
                event.message !== undefined) {
              ret = handler.call(handlerTarget, event.message, event.filename || '',
                event.lineno || 0, event.colno || 0,
                event.error === undefined ? null : event.error);
              if (ret === true) event.preventDefault();
            } else {
              ret = handler.call(handlerTarget, event);
              if (ret === false) event.preventDefault();
            }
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
    if (retargetTarget !== null) {
      const finalTarget = retargetId(retargetTarget, -1);
      event.target = finalTarget >= 0 ? wrapNode(finalTarget) : targetWrap;
      event.srcElement = event.target;
    } else {
      event.target = targetWrap;
      event.srcElement = targetWrap;
    }
    event._dispatching = false;
    event._passive = false;
    return !!event.defaultPrevented;
  }

  let reportingError = false;

  function safeErrorDisplay(value) {
    try {
      if (value === null) return 'null';
      if (value === undefined) return 'undefined';
      if (typeof value === 'string') return value;
      if (typeof value === 'object' || typeof value === 'function') {
        const name = value.name;
        const message = value.message;
        if (typeof message === 'string' && message !== '') {
          let text = message;
          if (typeof name === 'string' && name !== '' && name !== 'Error') {
            text = name + ': ' + message;
          }
          if (typeof value.stack === 'string' && value.stack !== '') {
            text += '\n' + value.stack;
          }
          return text;
        }
        if (typeof name === 'string' && name !== '') return name;
        try {
          const json = JSON.stringify(value);
          if (json !== undefined) return json;
        } catch (_e) {
          // fall through to String()
        }
      }
      return String(value);
    } catch (_e) {
      return '[unprintable]';
    }
  }

  function errorMessageOf(value) {
    try {
      if (value === null) return 'null';
      if (value === undefined) return 'undefined';
      if (typeof value === 'string') return value;
      if (typeof value === 'object' || typeof value === 'function') {
        const name = value.name;
        const message = value.message;
        if (typeof message === 'string' && message !== '') {
          if (typeof name === 'string' && name !== '' && name !== 'Error') {
            return name + ': ' + message;
          }
          return message;
        }
        if (typeof name === 'string' && name !== '') return name;
        try {
          const json = JSON.stringify(value);
          if (json !== undefined) return json;
        } catch (_e) {
          // fall through to String()
        }
      }
      return String(value);
    } catch (_e) {
      return '[unprintable]';
    }
  }

  function parseStackLocation(stack, skipInternal) {
    const lines = String(stack || '').split('\n');
    for (let i = 0; i < lines.length; i++) {
      const line = lines[i].trim();
      if (!line) continue;
      if (skipInternal && /(reportErrorEvent|reportErrorFn|reportListenerError|callerLocation|dispatchEventObject|invokeTimerCallback)/.test(line)) {
        continue;
      }
      let candidate = '';
      const open = line.lastIndexOf('(');
      if (open >= 0) {
        candidate = line.slice(open + 1).replace(/\)\s*$/, '').trim();
      } else if (line.indexOf('at ') === 0) {
        candidate = line.slice(3).trim();
      } else {
        candidate = line;
      }
      const m = /^(.*):(\d+):(\d+)$/.exec(candidate);
      if (!m) continue;
      const filename = m[1].trim();
      if (!filename || filename === '<anonymous>' || filename === 'native') continue;
      const lineno = Number(m[2]) || 0;
      const colno = Number(m[3]) || 0;
      if (lineno <= 0 && colno <= 0) continue;
      return { filename: filename, lineno: lineno, colno: colno };
    }
    return null;
  }

  function callerLocation() {
    try {
      return parseStackLocation(new Error().stack || '', true);
    } catch (_e) {
      return null;
    }
  }

  function reportErrorEvent(value, options) {
    let message = 'Error';
    let filename = '';
    let lineno = 0;
    let colno = 0;
    let stack = '';
    try {
      message = errorMessageOf(value);
      if (value && typeof value === 'object') {
        if (typeof value.stack === 'string') stack = value.stack;
        if (typeof value.fileName === 'string' && value.fileName !== '') {
          filename = value.fileName;
        } else if (typeof value.filename === 'string' && value.filename !== '') {
          filename = value.filename;
        }
        const rawLine = value.lineNumber !== undefined ? value.lineNumber : value.lineno;
        const rawCol = value.columnNumber !== undefined ? value.columnNumber : value.colno;
        const ln = Number(rawLine);
        const cn = Number(rawCol);
        if (isFinite(ln) && ln > 0) lineno = Math.floor(ln);
        if (isFinite(cn) && cn > 0) colno = Math.floor(cn);
      }
    } catch (_e) {
      message = 'Error';
    }
    if (!filename || lineno === 0 || colno === 0) {
      let loc = stack ? parseStackLocation(stack, true) : null;
      if (!loc) loc = callerLocation();
      if (loc) {
        if (!filename) filename = loc.filename;
        if (lineno === 0) lineno = loc.lineno;
        if (colno === 0) colno = loc.colno;
      }
    }
    if (options && typeof options === 'object') {
      if (!filename && typeof options.filename === 'string') filename = options.filename;
      if (lineno === 0 && Number(options.lineno) > 0) lineno = Math.floor(Number(options.lineno));
      if (colno === 0 && Number(options.colno) > 0) colno = Math.floor(Number(options.colno));
    }
    if (!filename && typeof documentObj !== 'undefined' && documentObj) {
      try {
        const url = documentObj.URL;
        if (typeof url === 'string') filename = url;
      } catch (_e) {
        // ignore
      }
    }
    let display = 'Uncaught ' + message;
    if (stack !== '') display += '\n' + stack;
    try {
      __native.consoleLog('error', display);
    } catch (_e) {
      // ignore logging failures
    }
    if (reportingError) return;
    reportingError = true;
    try {
      const event = new ErrorEvent('error', {
        message: message,
        filename: filename,
        lineno: lineno,
        colno: colno,
        error: value,
        cancelable: true,
      });
      event.isTrusted = true;
      dispatchEventObject(windowObj, event, true);
    } catch (err) {
      try {
        __native.consoleLog('error', 'Uncaught ' + safeErrorDisplay(err));
      } catch (_e) {
        // ignore logging failures
      }
    } finally {
      reportingError = false;
    }
  }

  function reportErrorFn(error) {
    reportErrorEvent(error, null);
  }

  const pendingRejections = new Map();
  const reportedRejections = new Map();
  const handledRejections = [];
  let rejectionFlushScheduled = false;

  function scheduleRejectionFlush() {
    if (rejectionFlushScheduled) return;
    rejectionFlushScheduled = true;
    Promise.resolve().then(function () {
      rejectionFlushScheduled = false;
      const handled = handledRejections.splice(0, handledRejections.length);
      for (let i = 0; i < handled.length; i++) {
        const entry = handled[i];
        const event = new PromiseRejectionEvent('rejectionhandled', {
          promise: entry.promise,
          reason: entry.reason,
          cancelable: false,
        });
        event.isTrusted = true;
        dispatchEventObject(windowObj, event, true);
      }
      const pending = Array.from(pendingRejections.entries());
      pendingRejections.clear();
      for (let i = 0; i < pending.length; i++) {
        const promise = pending[i][0];
        const reason = pending[i][1];
        reportedRejections.set(promise, reason);
        const event = new PromiseRejectionEvent('unhandledrejection', {
          promise: promise,
          reason: reason,
          cancelable: true,
        });
        event.isTrusted = true;
        const prevented = dispatchEventObject(windowObj, event, true);
        if (!prevented) {
          try {
            __native.consoleLog('error', 'Uncaught (in promise) ' + safeErrorDisplay(reason));
          } catch (_e) {
            // ignore logging failures
          }
        }
      }
    });
  }

  function browserRejectionTracker(promise, reason, isHandled) {
    if (isHandled) {
      pendingRejections.delete(promise);
      if (reportedRejections.has(promise)) {
        reportedRejections.delete(promise);
        handledRejections.push({ promise: promise, reason: reason });
        scheduleRejectionFlush();
      }
      return;
    }
    if (!pendingRejections.has(promise)) pendingRejections.set(promise, reason);
    scheduleRejectionFlush();
  }

  function dispatchInternal(targetId, type, bubbles, cancelable, detail) {
    const event = createNativeEvent(String(type), !!bubbles, !!cancelable, detail);
    event.isTrusted = true;
    const typeName = String(type);
    if (typeName === 'click' || typeName === 'dblclick' ||
        typeName === 'mousedown' || typeName === 'mouseup' || typeName === 'mousemove' ||
        typeName === 'mouseover' || typeName === 'mouseout' || typeName === 'mouseenter' ||
        typeName === 'mouseleave' || typeName === 'wheel' ||
        typeName === 'keydown' || typeName === 'keyup' || typeName === 'keypress' ||
        typeName === 'input' || typeName === 'change' || typeName === 'submit' ||
        typeName === 'reset' || typeName === 'focus' || typeName === 'blur' ||
        typeName === 'focusin' || typeName === 'focusout' || typeName === 'scroll' ||
        typeName === 'pointerdown' || typeName === 'pointerup' || typeName === 'pointermove' ||
        typeName === 'pointerover' || typeName === 'pointerout' || typeName === 'pointerenter' ||
        typeName === 'pointerleave' || typeName === 'touchstart' || typeName === 'touchmove' ||
        typeName === 'touchend' || typeName === 'touchcancel') {
      event.composed = true;
    }
    return dispatchEventObject(targetId, event, true);
  }

  windowObj.__browser_dispatch = function (targetId, type, bubbles, cancelable, detail) {
    return dispatchInternal(targetId, type, bubbles, cancelable, detail);
  };

  let readyState = 'loading';
  let documentVisibility = 'visible';
  let documentHidden = false;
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
    } else if (phase === 'beforeunload') {
      const event = new Event('beforeunload', { bubbles: false, cancelable: true });
      event.isTrusted = true;
      dispatchEventObject(WINDOW_TARGET, event, true);
    } else if (phase === 'pagehide') {
      const event = new Event('pagehide', { bubbles: false, cancelable: false });
      try { event.persisted = false; } catch (_e) {}
      event.isTrusted = true;
      dispatchEventObject(WINDOW_TARGET, event, true);
    } else if (phase === 'unload') {
      const event = new Event('unload', { bubbles: false, cancelable: false });
      event.isTrusted = true;
      dispatchEventObject(WINDOW_TARGET, event, true);
    }
  }
  windowObj.__browser_lifecycle = lifecycle;
  windowObj.__browser_visibility_change = function (visible) {
    const next = visible ? 'visible' : 'hidden';
    const hidden = !visible;
    if (documentVisibility === next && documentHidden === hidden) return;
    documentVisibility = next;
    documentHidden = hidden;
    const event = new Event('visibilitychange', { bubbles: true, cancelable: false });
    event.isTrusted = true;
    dispatchEventObject(DOCUMENT_TARGET, event, true);
  };
  windowObj.__browser_has_pending_work = function () {
    return timers.size > 0 || nativeStreamRecords.size > 0;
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
      let matchedOpts = null;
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
        matchedOpts = opts;
        break;
      }
      if (!matchedOpts) continue;
      const includeOldValue = type === 'attributes'
        ? matchedOpts.attributeOldValue
        : (type === 'characterData' ? matchedOpts.characterDataOldValue : false);
      observer._queue.push({
        type: type,
        target: target,
        addedNodes: addedNodes,
        removedNodes: removedNodes,
        previousSibling: previousSibling,
        nextSibling: nextSibling,
        attributeName: attributeName,
        attributeNamespace: null,
        oldValue: includeOldValue ? oldValue : null,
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
  // ResizeObserver / IntersectionObserver
  // -------------------------------------------------------------------

  const resizeObservers = [];
  const intersectionObservers = [];
  let observerCheckScheduled = false;
  let observerFlushScheduled = false;

  function singleViewportRect(raw) {
    const rects = viewportRectsFromFlat(raw);
    return rects.length > 0 ? rects[0] : new DOMRect(0, 0, 0, 0);
  }

  function nodeContentRectViewport(node) {
    if (!node || typeof node !== 'object' || typeof node.__nodeId !== 'number') {
      return new DOMRect(0, 0, 0, 0);
    }
    return singleViewportRect(__native.nodeContentRect(node.__nodeId));
  }

  function nodeBorderRectViewport(node) {
    if (!node || typeof node !== 'object' || typeof node.__nodeId !== 'number') {
      return new DOMRect(0, 0, 0, 0);
    }
    return singleViewportRect(__native.nodeRect(node.__nodeId));
  }

  function scheduleObserverCheck() {
    if (observerCheckScheduled) return;
    observerCheckScheduled = true;
    Promise.resolve().then(function () {
      observerCheckScheduled = false;
      runObserverChecks();
    });
  }

  function scheduleObserverFlush() {
    if (observerFlushScheduled) return;
    observerFlushScheduled = true;
    Promise.resolve().then(function () {
      observerFlushScheduled = false;
      const resize = resizeObservers.slice();
      for (let i = 0; i < resize.length; i++) {
        const observer = resize[i];
        if (!observer._pending.length) continue;
        const entries = observer._pending;
        observer._pending = [];
        try {
          observer._callback.call(observer, entries, observer);
        } catch (err) {
          reportListenerError(err);
        }
      }
      const intersect = intersectionObservers.slice();
      for (let i = 0; i < intersect.length; i++) {
        const observer = intersect[i];
        if (!observer._pending.length) continue;
        const entries = observer._pending;
        observer._pending = [];
        try {
          observer._callback.call(observer, entries, observer);
        } catch (err) {
          reportListenerError(err);
        }
      }
    });
  }

  function ResizeObserver(callback) {
    if (!(this instanceof ResizeObserver)) {
      throw new TypeError("Failed to construct 'ResizeObserver': Please use the 'new' operator.");
    }
    if (typeof callback !== 'function') {
      throw new TypeError("Failed to construct 'ResizeObserver': parameter 1 is not a function.");
    }
    defineHidden(this, '_callback', callback, false);
    defineHidden(this, '_targets', [], true);
    defineHidden(this, '_pending', [], true);
    resizeObservers.push(this);
  }
  ResizeObserver.prototype = Object.create(Object.prototype);
  Object.defineProperty(ResizeObserver.prototype, 'constructor', {
    value: ResizeObserver, writable: true, enumerable: false, configurable: true,
  });
  function makeObserverBoxSize(inlineSize, blockSize) {
    const sizes = [{ inlineSize: inlineSize, blockSize: blockSize }];
    Object.defineProperty(sizes, 'item', {
      configurable: true, enumerable: false,
      value: function (index) {
        const i = Number(index) | 0;
        return i >= 0 && i < this.length ? this[i] : null;
      },
    });
    return sizes;
  }

  function ResizeObserverEntry(target, contentRect, borderW, borderH, contentW, contentH, deviceW, deviceH) {
    defineHidden(this, '_target', target, true);
    defineHidden(this, '_contentRect', contentRect, true);
    defineHidden(this, '_borderBoxSize', makeObserverBoxSize(borderW, borderH), true);
    defineHidden(this, '_contentBoxSize', makeObserverBoxSize(contentW, contentH), true);
    defineHidden(this, '_devicePixelContentBoxSize', makeObserverBoxSize(deviceW, deviceH), true);
  }
  Object.defineProperties(ResizeObserverEntry.prototype, {
    target: { configurable: true, enumerable: true, get: function () { return this._target; } },
    contentRect: { configurable: true, enumerable: true, get: function () { return this._contentRect; } },
    borderBoxSize: { configurable: true, enumerable: true, get: function () { return this._borderBoxSize; } },
    contentBoxSize: { configurable: true, enumerable: true, get: function () { return this._contentBoxSize; } },
    devicePixelContentBoxSize: { configurable: true, enumerable: true, get: function () { return this._devicePixelContentBoxSize; } },
  });
  ResizeObserver.prototype.observe = function (target, options) {
    if (!target || typeof target !== 'object' || typeof target.__nodeId !== 'number' || target.nodeType !== 1) {
      throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 1 is not of type 'Element'.");
    }
    let box = 'content-box';
    if (options !== undefined && options !== null) {
      if (typeof options !== 'object') {
        throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': parameter 2 is not of type 'ResizeObserverOptions'.");
      }
      if (options.box !== undefined) {
        box = String(options.box);
        if (box !== 'content-box' && box !== 'border-box' && box !== 'device-pixel-content-box') {
          throw new TypeError("Failed to execute 'observe' on 'ResizeObserver': The provided value '" + box + "' is not a valid enum value of type ResizeObserverBoxOptions.");
        }
      }
    }
    for (let i = 0; i < this._targets.length; i++) {
      if (this._targets[i].target === target) {
        if (this._targets[i].box === box) return;
        this._targets[i].box = box;
        this._targets[i].has = false;
        scheduleObserverCheck();
        return;
      }
    }
    this._targets.push({ target: target, box: box, has: false, width: 0, height: 0, dpr: 0 });
    scheduleObserverCheck();
  };
  ResizeObserver.prototype.unobserve = function (target) {
    this._targets = this._targets.filter(function (entry) { return entry.target !== target; });
  };
  ResizeObserver.prototype.disconnect = function () {
    this._targets = [];
    this._pending = [];
  };

  function parseRootMarginEntry(part) {
    const match = /^([+-]?(?:\d+\.?\d*|\.\d+))(%|px)?$/i.exec(String(part).trim());
    if (!match) return { value: 0, unit: 'px' };
    const value = parseFloat(match[1]);
    if (!isFinite(value)) return { value: 0, unit: 'px' };
    const unit = match[2] && match[2] === '%' ? '%' : 'px';
    return { value: value, unit: unit };
  }

  function zeroRootMargin() {
    return [
      { value: 0, unit: 'px' }, { value: 0, unit: 'px' },
      { value: 0, unit: 'px' }, { value: 0, unit: 'px' },
    ];
  }

  function parseRootMargin(value) {
    if (value === undefined || value === null) return zeroRootMargin();
    const parts = String(value).trim().split(/\s+/).filter(Boolean);
    if (parts.length === 0 || parts.length > 4) return zeroRootMargin();
    const entries = parts.map(parseRootMarginEntry);
    if (entries.length === 1) return [entries[0], entries[0], entries[0], entries[0]];
    if (entries.length === 2) return [entries[0], entries[1], entries[0], entries[1]];
    if (entries.length === 3) return [entries[0], entries[1], entries[2], entries[1]];
    return [entries[0], entries[1], entries[2], entries[3]];
  }

  function serializeRootMargin(margin) {
    return margin.map(function (entry) {
      const value = entry && typeof entry.value === 'number' && isFinite(entry.value) ? entry.value : 0;
      const unit = entry && entry.unit === '%' ? '%' : 'px';
      return String(value) + unit;
    }).join(' ');
  }

  function normalizeThresholds(value) {
    if (value === undefined) return [0];
    const list = Array.isArray(value) ? value.slice() : [value];
    const out = [];
    for (let i = 0; i < list.length; i++) {
      const n = Number(list[i]);
      if (!isFinite(n) || n < 0 || n > 1) {
        throw new RangeError('IntersectionObserver threshold must be between 0 and 1.');
      }
      out.push(n);
    }
    if (out.length === 0) out.push(0);
    out.sort(function (a, b) { return a - b; });
    const unique = [];
    for (let i = 0; i < out.length; i++) {
      if (unique.length === 0 || unique[unique.length - 1] !== out[i]) unique.push(out[i]);
    }
    return unique;
  }

  function IntersectionObserver(callback, options) {
    if (!(this instanceof IntersectionObserver)) {
      throw new TypeError("Failed to construct 'IntersectionObserver': Please use the 'new' operator.");
    }
    if (typeof callback !== 'function') {
      throw new TypeError("Failed to construct 'IntersectionObserver': parameter 1 is not a function.");
    }
    const opts = options && typeof options === 'object' ? options : {};
    if (opts.root !== undefined && opts.root !== null && typeof opts.root.__nodeId !== 'number') {
      throw new TypeError("Failed to construct 'IntersectionObserver': root must be an Element or Document.");
    }
    defineHidden(this, '_callback', callback, false);
    defineHidden(this, '_root', opts.root === undefined ? null : opts.root, false);
    defineHidden(this, '_rootMargin', parseRootMargin(opts.rootMargin), false);
    defineHidden(this, '_thresholds', normalizeThresholds(opts.threshold), false);
    defineHidden(this, '_targets', [], true);
    defineHidden(this, '_pending', [], true);
    intersectionObservers.push(this);
  }
  IntersectionObserver.prototype = Object.create(Object.prototype);
  Object.defineProperty(IntersectionObserver.prototype, 'constructor', {
    value: IntersectionObserver, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperty(IntersectionObserver.prototype, 'root', {
    configurable: true, enumerable: true, get: function () { return this._root; },
  });
  Object.defineProperty(IntersectionObserver.prototype, 'rootMargin', {
    configurable: true, enumerable: true,
    get: function () { return serializeRootMargin(this._rootMargin); },
  });
  Object.defineProperty(IntersectionObserver.prototype, 'thresholds', {
    configurable: true, enumerable: true, get: function () { return this._thresholds.slice(); },
  });
  IntersectionObserver.prototype.observe = function (target) {
    if (!target || typeof target !== 'object' || typeof target.__nodeId !== 'number') {
      throw new TypeError("Failed to execute 'observe' on 'IntersectionObserver': parameter 1 is not of type 'Element'.");
    }
    for (let i = 0; i < this._targets.length; i++) {
      if (this._targets[i].target === target) return;
    }
    this._targets.push({
      target: target, has: false, isIntersecting: false, ratio: 0, thresholdIndex: -1,
    });
    scheduleObserverCheck();
  };
  IntersectionObserver.prototype.unobserve = function (target) {
    this._targets = this._targets.filter(function (entry) { return entry.target !== target; });
  };
  IntersectionObserver.prototype.disconnect = function () {
    this._targets = [];
    this._pending = [];
  };
  IntersectionObserver.prototype.takeRecords = function () {
    const records = this._pending;
    this._pending = [];
    return records;
  };

  function rootElementScrollportRect(root) {
    let borderRect = root.getBoundingClientRect();
    try {
      const style = getComputedStyleFn(root);
      const left = parseFloat(style.borderLeftWidth) || 0;
      const right = parseFloat(style.borderRightWidth) || 0;
      const top = parseFloat(style.borderTopWidth) || 0;
      const bottom = parseFloat(style.borderBottomWidth) || 0;
      if (left + right < borderRect.width && top + bottom < borderRect.height) {
        return new DOMRect(
          borderRect.x + left,
          borderRect.y + top,
          Math.max(0, borderRect.width - left - right),
          Math.max(0, borderRect.height - top - bottom)
        );
      }
    } catch (_e) {
      // Fall back to the border rect when computed style is unavailable.
    }
    return borderRect;
  }

  function IntersectionObserverEntry(init) {
    defineHidden(this, 'time', init.time, true);
    defineHidden(this, 'rootBounds', init.rootBounds, true);
    defineHidden(this, 'boundingClientRect', init.boundingClientRect, true);
    defineHidden(this, 'intersectionRect', init.intersectionRect, true);
    defineHidden(this, 'isIntersecting', init.isIntersecting, true);
    defineHidden(this, 'intersectionRatio', init.intersectionRatio, true);
    defineHidden(this, 'target', init.target, true);
  }

  function computeIntersection(observer, target) {
    const margin = observer._rootMargin;
    let rootRect;
    if (observer._root && observer._root.nodeType === 1 &&
        typeof observer._root.getBoundingClientRect === 'function') {
      rootRect = rootElementScrollportRect(observer._root);
    } else {
      rootRect = new DOMRect(0, 0, windowObj.innerWidth || 0, windowObj.innerHeight || 0);
    }
    const resolveMargin = function (entry, basis) {
      if (!entry) return 0;
      return entry.unit === '%' ? entry.value * basis / 100 : entry.value;
    };
    const top = resolveMargin(margin[0], rootRect.height);
    const right = resolveMargin(margin[1], rootRect.width);
    const bottom = resolveMargin(margin[2], rootRect.height);
    const left = resolveMargin(margin[3], rootRect.width);
    const rootBounds = new DOMRect(
      rootRect.x - left,
      rootRect.y - top,
      rootRect.width + left + right,
      rootRect.height + top + bottom
    );
    const targetRect = target.getBoundingClientRect();
    const connected = target.isConnected !== false;
    const hasBox = typeof __native.nodeHasBox === 'function'
      ? !!__native.nodeHasBox(target.__nodeId)
      : true;
    const x0 = Math.max(rootBounds.left, targetRect.left);
    const y0 = Math.max(rootBounds.top, targetRect.top);
    const x1 = Math.min(rootBounds.right, targetRect.right);
    const y1 = Math.min(rootBounds.bottom, targetRect.bottom);
    const targetW = Math.max(0, targetRect.width);
    const targetH = Math.max(0, targetRect.height);
    const rootW = Math.max(0, rootBounds.width);
    const rootH = Math.max(0, rootBounds.height);
    const touching = connected && hasBox && rootBounds.width >= 0 && rootBounds.height >= 0 &&
      targetRect.width >= 0 && targetRect.height >= 0 && x0 <= x1 && y0 <= y1;
    const iw = touching ? Math.max(0, x1 - x0) : 0;
    const ih = touching ? Math.max(0, y1 - y0) : 0;
    const intersectionRect = touching
      ? new DOMRect(x0, y0, iw, ih)
      : new DOMRect(0, 0, 0, 0);
    const targetArea = targetW * targetH;
    const rootArea = rootW * rootH;
    let ratio = 0;
    if (connected && touching) {
      if (targetArea > 0) {
        ratio = Math.max(0, Math.min(1, (iw * ih) / targetArea));
      } else {
        ratio = 1;
      }
    }
    return new IntersectionObserverEntry({
      target: target,
      boundingClientRect: targetRect,
      intersectionRect: intersectionRect,
      rootBounds: rootBounds,
      isIntersecting: touching,
      intersectionRatio: ratio,
      time: performanceObj.now(),
    });
  }

  function runObserverChecks() {
    let queued = false;
    const resize = resizeObservers.slice();
    for (let i = 0; i < resize.length; i++) {
      const observer = resize[i];
      for (let j = 0; j < observer._targets.length; j++) {
        const entry = observer._targets[j];
        if (!entry.target || typeof entry.target.__nodeId !== 'number') continue;
        if (entry.target.isConnected === false) {
          entry.has = false;
          continue;
        }
        const rect = nodeContentRectViewport(entry.target);
        const width = Math.max(0, rect.width);
        const height = Math.max(0, rect.height);
        const border = nodeBorderRectViewport(entry.target);
        const borderW = Math.max(0, border.width);
        const borderH = Math.max(0, border.height);
        const dpr = Number(windowObj.devicePixelRatio) || 1;
        const deviceW = width * dpr;
        const deviceH = height * dpr;
        const box = entry.box || 'content-box';
        let observedW = width;
        let observedH = height;
        if (box === 'border-box') {
          observedW = borderW;
          observedH = borderH;
        } else if (box === 'device-pixel-content-box') {
          observedW = deviceW;
          observedH = deviceH;
        }
        if (!entry.has || observedW !== entry.width || observedH !== entry.height ||
            (box === 'device-pixel-content-box' && entry.dpr !== dpr)) {
          entry.has = true;
          entry.width = observedW;
          entry.height = observedH;
          entry.dpr = dpr;
          observer._pending.push(new ResizeObserverEntry(
            entry.target, rect, borderW, borderH, width, height, deviceW, deviceH
          ));
          queued = true;
        }
      }
    }
    const intersect = intersectionObservers.slice();
    for (let i = 0; i < intersect.length; i++) {
      const observer = intersect[i];
      for (let j = 0; j < observer._targets.length; j++) {
        const entry = observer._targets[j];
        if (!entry.target || typeof entry.target.__nodeId !== 'number') continue;
        const result = computeIntersection(observer, entry.target);
        let thresholdIndex = -1;
        for (let k = 0; k < observer._thresholds.length; k++) {
          if (result.intersectionRatio >= observer._thresholds[k]) thresholdIndex = k;
        }
        const changed = !entry.has ||
          entry.isIntersecting !== result.isIntersecting ||
          entry.thresholdIndex !== thresholdIndex;
        entry.has = true;
        entry.isIntersecting = result.isIntersecting;
        entry.ratio = result.intersectionRatio;
        entry.thresholdIndex = thresholdIndex;
        if (changed) {
          observer._pending.push(result);
          queued = true;
        }
      }
    }
    if (queued) scheduleObserverFlush();
    return queued || observerFlushScheduled;
  }

  windowObj.__browser_run_observers = function () {
    return runObserverChecks();
  };

  // -------------------------------------------------------------------
  // Node wrappers
  // -------------------------------------------------------------------

  function isFragment(value) {
    if (!value || typeof value !== 'object') return false;
    if (value.__fragment === true) return true;
    if (typeof value.__nodeId !== 'number' || value.__nodeId < 0) return false;
    if (nodeKindOf(value.__nodeId) !== 11) return false;
    return !isShadowRootId(value.__nodeId);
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
      const parentId = __native.parentNode ? __native.parentNode(wrapper.__nodeId) : -1;
      if (parentId >= 0) {
        const parentWrap = wrapNode(parentId);
        const wasConnected = isConnectedId(parentId);
        const prev = wrapper.previousSibling;
        const next = wrapper.nextSibling;
        __native.removeNode(wrapper.__nodeId);
        if (wasConnected) disconnectSubtree(wrapper.__nodeId);
        queueMutationRecord(parentWrap, 'childList', {
          removedNodes: [wrapper],
          previousSibling: prev,
          nextSibling: next,
        });
        scheduleSlotRefresh();
        return true;
      }
    }
    return false;
  }

  function toNode(value, doc) {
    if (typeof value === 'string') return (doc || documentObj).createTextNode(value);
    return value;
  }

  function NodeList() {
    throw new TypeError('Illegal constructor');
  }
  NodeList.prototype = Object.create(Array.prototype);
  Object.defineProperty(NodeList.prototype, 'constructor', {
    value: NodeList, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(NodeList.prototype, {
    item: {
      configurable: true, writable: true, enumerable: true,
      value: function (index) {
        const i = Number(index);
        return i >= 0 && i < this.length ? this[i] : null;
      },
    },
  });
  if (typeof Symbol !== 'undefined' && Symbol.species) {
    Object.defineProperty(NodeList, Symbol.species, {
      configurable: true, enumerable: false, get: function () { return Array; },
    });
  }

  function HTMLCollection() {
    throw new TypeError('Illegal constructor');
  }
  HTMLCollection.prototype = Object.create(Array.prototype);
  Object.defineProperty(HTMLCollection.prototype, 'constructor', {
    value: HTMLCollection, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(HTMLCollection.prototype, {
    item: {
      configurable: true, writable: true, enumerable: true,
      value: function (index) {
        const i = Number(index);
        return i >= 0 && i < this.length ? this[i] : null;
      },
    },
    namedItem: {
      configurable: true, writable: true, enumerable: true,
      value: function (name) {
        const want = String(name);
        for (let i = 0; i < this.length; i++) {
          const el = this[i];
          if (el && el.nodeType === 1 && el.id === want) return el;
        }
        for (let i = 0; i < this.length; i++) {
          const el = this[i];
          if (!el || el.nodeType !== 1 || typeof el.getAttribute !== 'function') continue;
          if (el.getAttribute('name') === want) return el;
        }
        return null;
      },
    },
  });
  if (typeof Symbol !== 'undefined' && Symbol.species) {
    Object.defineProperty(HTMLCollection, Symbol.species, {
      configurable: true, enumerable: false, get: function () { return Array; },
    });
  }

  function makeNodeList(items) {
    const out = items && typeof items.slice === 'function'
      ? items.slice()
      : Array.prototype.slice.call(items || []);
    Object.setPrototypeOf(out, NodeList.prototype);
    return out;
  }

  function makeHTMLCollection(items) {
    const out = items && typeof items.slice === 'function'
      ? items.slice()
      : Array.prototype.slice.call(items || []);
    Object.setPrototypeOf(out, HTMLCollection.prototype);
    return out;
  }

  function setCharacterDataValue(wrapper, value) {
    const id = nodeIdOf(wrapper);
    const old = attrOrNull(__native.textContent(id)) || '';
    const next = asString(value);
    if (old === next) return;
    __native.setTextContent(id, next);
    queueMutationRecord(wrapper, 'characterData', { oldValue: old });
  }

  const NODE_PROTO = {
    get nodeType() {
      const id = nodeIdOf(this);
      return nodeKindOf(id);
    },
    get tagName() {
      const id = nodeIdOf(this);
      if (nodeKindOf(id) !== 1) return null;
      const t = __native.tagName(id);
      return t === undefined || t === null ? null : String(t).toUpperCase();
    },
    get nodeName() {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind === 9) return '#document';
      if (kind === 11) return '#document-fragment';
      if (kind === 3) return '#text';
      if (kind === 8) return '#comment';
      if (kind === 10) return '#document-type';
      const t = __native.tagName(id);
      return t === undefined || t === null ? '#text' : String(t).toUpperCase();
    },
    get localName() {
      const id = nodeIdOf(this);
      if (nodeKindOf(id) !== 1) return null;
      const t = __native.tagName(id);
      return t === undefined || t === null ? null : String(t);
    },
    get namespaceURI() {
      const id = nodeIdOf(this);
      if (nodeKindOf(id) !== 1) return null;
      const ns = __native.namespaceURI(id);
      if (ns !== undefined && ns !== null) {
        const text = String(ns);
        return text === '' ? null : text;
      }
      return 'http://www.w3.org/1999/xhtml';
    },
    get prefix() {
      return null;
    },
    get ownerDocument() {
      const id = nodeIdOf(this);
      if (nodeKindOf(id) === 9) return null;
      const docId = ownerDocumentIdOf(id);
      return docId >= 0 ? wrapNode(docId) : documentObj;
    },
    get nodeValue() {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind === 1 || kind === 9 || kind === 11 || kind === 10) return null;
      return this.textContent;
    },
    set nodeValue(value) {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind === 3 || kind === 4 || kind === 7 || kind === 8) {
        setCharacterDataValue(this, value);
      }
    },
    get id() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.getAttribute(id, 'id')) || '';
    },
    set id(value) {
      const id = nodeIdOf(this);
      setAttributeById(id, 'id', asString(value));
    },
    get className() {
      const id = nodeIdOf(this);
      return attrOrNull(__native.getClassList(id)) || '';
    },
    set className(value) {
      const id = nodeIdOf(this);
      setAttributeById(id, 'class', asString(value));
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
    set style(value) {
      const id = nodeIdOf(this);
      const text = asString(value);
      if (text === '') removeAttributeById(id, 'style');
      else setAttributeById(id, 'style', text);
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
      const kind = nodeKindOf(id);
      if (kind === 1 || kind === 11) {
        let targetId = id;
        let targetWrap = this;
        if (kind === 1 && tagLowerOf(id) === 'template' && typeof __native.templateContent === 'function') {
          const contentId = Number(__native.templateContent(id));
          if (contentId >= 0) {
            targetId = contentId;
            targetWrap = wrapNode(contentId);
          }
        }
        const oldKids = targetWrap.childNodes.slice();
        const wasConnected = isConnectedId(targetId);
        for (let i = 0; i < oldKids.length; i++) {
          const kidId = oldKids[i].__nodeId;
          if (typeof kidId === 'number') __native.removeChild(targetId, kidId);
        }
        if (wasConnected) {
          for (let i = 0; i < oldKids.length; i++) {
            const kidId = oldKids[i].__nodeId;
            if (typeof kidId === 'number') disconnectSubtree(kidId);
          }
        }
        for (let i = 0; i < oldKids.length; i++) {
          const kidId = oldKids[i].__nodeId;
          if (typeof kidId === 'number') {
            purgeSubtree(kidId);
            nodeCache.delete(kidId);
            listeners.delete(kidId);
          }
        }
        __native.setTextContent(targetId, text);
        const newKids = targetWrap.childNodes.slice();
        queueMutationRecord(targetWrap, 'childList', {
          addedNodes: newKids,
          removedNodes: oldKids,
          previousSibling: null,
          nextSibling: null,
        });
        if (wasConnected) connectSubtree(targetId);
        else if (kind === 11 && isShadowRootId(targetId) &&
                 ownerDocumentIdOf(targetId) === DOCUMENT_TARGET) {
          upgradeSubtree(targetId);
        }
        scheduleSlotRefresh();
      } else if (kind === 3 || kind === 4 || kind === 7 || kind === 8) {
        setCharacterDataValue(this, text);
      }
    },
    get innerHTML() {
      const id = nodeIdOf(this);
      if (nodeKindOf(id) === 1 && tagLowerOf(id) === 'template' && typeof __native.templateContent === 'function') {
        const contentId = Number(__native.templateContent(id));
        if (contentId >= 0) return attrOrNull(__native.innerHTML(contentId));
      }
      return attrOrNull(__native.innerHTML(id));
    },
    set innerHTML(value) {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind === 1 && tagLowerOf(id) === 'template' && typeof __native.templateContent === 'function') {
        const contentId = Number(__native.templateContent(id));
        if (contentId >= 0) {
          wrapNode(contentId).innerHTML = value;
          return;
        }
      }
      const wasConnected = isConnectedId(id);
      const oldKids = (wasConnected && (customCandidateMap !== null || customElementsRegistry.size > 0)) || mutationObservers.length > 0
        ? this.childNodes.slice()
        : __native.childNodes(id).map(function (kidId) { return nodeCache.get(kidId) || { __nodeId: kidId }; });
      __native.setInnerHTML(id, asString(value));
      if (wasConnected && (customCandidateMap !== null || customElementsRegistry.size > 0)) {
        for (let i = 0; i < oldKids.length; i++) {
          const kidId = oldKids[i].__nodeId;
          if (typeof kidId === 'number') disconnectSubtree(kidId);
        }
      }
      for (let i = 0; i < oldKids.length; i++) {
        const kidId = oldKids[i].__nodeId;
        if (typeof kidId === 'number') {
          purgeSubtree(kidId);
          nodeCache.delete(kidId);
          listeners.delete(kidId);
        }
      }
      if (mutationObservers.length > 0) {
        const newKids = this.childNodes.slice();
        queueMutationRecord(this, 'childList', {
          addedNodes: newKids,
          removedNodes: oldKids,
          previousSibling: null,
          nextSibling: null,
        });
      }
      if (kind === 1 || kind === 11) {
        if (customCandidateMap !== null || customElementsRegistry.size > 0) {
          if (wasConnected) {
            connectSubtree(id);
          } else if (kind === 1 && tagLowerOf(id) !== 'template' &&
                     ownerDocumentIdOf(id) === DOCUMENT_TARGET) {
            upgradeSubtree(id);
          } else if (kind === 11 && isShadowRootId(id) &&
                     ownerDocumentIdOf(id) === DOCUMENT_TARGET) {
            upgradeSubtree(id);
          }
        }
        scheduleSlotRefresh();
      }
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
      return makeNodeList(__native.childNodes(id).map(wrapNode));
    },
    get children() {
      const id = nodeIdOf(this);
      return makeHTMLCollection(__native.childNodes(id)
        .filter(function (k) { return __native.isElement(k); })
        .map(wrapNode));
    },
    get childElementCount() {
      return this.children.length;
    },
    get firstChild() {
      const id = nodeIdOf(this);
      if (typeof __native.firstChild === 'function') {
        const kid = Number(__native.firstChild(id));
        return kid >= 0 ? wrapNode(kid) : null;
      }
      const kids = __native.childNodes(id);
      return kids.length > 0 ? wrapNode(kids[0]) : null;
    },
    get lastChild() {
      const id = nodeIdOf(this);
      if (typeof __native.lastChild === 'function') {
        const kid = Number(__native.lastChild(id));
        return kid >= 0 ? wrapNode(kid) : null;
      }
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
        const items = child.childNodes.slice();
        for (let i = 0; i < items.length; i++) this.appendChild(items[i]);
        return child;
      }
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      detachWrapper(child);
      const prev = mutationObservers.length > 0 ? this.lastChild : null;
      if (__native.appendChild(id, childId)) {
        if (mutationObservers.length > 0) {
          queueMutationRecord(this, 'childList', {
            addedNodes: [child],
            previousSibling: prev,
            nextSibling: null,
          });
        }
        onNodeInserted(id, childId);
        return child;
      }
      return null;
    },
    insertBefore(child, reference) {
      if (isFragment(child)) {
        const items = child.childNodes.slice();
        for (let i = 0; i < items.length; i++) this.insertBefore(items[i], reference);
        return child;
      }
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      const refId = reference === undefined || reference === null ? undefined : unwrapNode(reference);
      detachWrapper(child);
      const prev = mutationObservers.length > 0
        ? (reference === undefined || reference === null ? this.lastChild : reference.previousSibling)
        : null;
      const next = mutationObservers.length > 0
        ? (reference === undefined || reference === null ? null : reference)
        : null;
      if (__native.insertBefore(id, childId, refId)) {
        if (mutationObservers.length > 0) {
          queueMutationRecord(this, 'childList', {
            addedNodes: [child],
            previousSibling: prev,
            nextSibling: next,
          });
        }
        onNodeInserted(id, childId);
        return child;
      }
      return null;
    },
    removeChild(child) {
      const id = nodeIdOf(this);
      const childId = unwrapNode(child);
      const wasConnected = isConnectedId(id);
      const prev = mutationObservers.length > 0 ? child.previousSibling : null;
      const next = mutationObservers.length > 0 ? child.nextSibling : null;
      if (__native.removeChild(id, childId)) {
        if (wasConnected) disconnectSubtree(childId);
        if (mutationObservers.length > 0) {
          queueMutationRecord(this, 'childList', {
            removedNodes: [child],
            previousSibling: prev,
            nextSibling: next,
          });
        }
        scheduleSlotRefresh();
        return child;
      }
      return null;
    },
    replaceChild(newChild, oldChild) {
      if (newChild === oldChild) return oldChild;
      this.insertBefore(newChild, oldChild);
      return this.removeChild(oldChild);
    },
    remove() {
      detachWrapper(this);
    },
    before(...items) {
      const parent = this.parentNode;
      if (!parent) return;
      const doc = this.ownerDocument || documentObj;
      for (let i = 0; i < items.length; i++) {
        parent.insertBefore(toNode(items[i], doc), this);
      }
    },
    after(...items) {
      const parent = this.parentNode;
      if (!parent) return;
      const doc = this.ownerDocument || documentObj;
      const ref = this.nextSibling;
      for (let i = 0; i < items.length; i++) {
        parent.insertBefore(toNode(items[i], doc), ref);
      }
    },
    replaceWith(...items) {
      const parent = this.parentNode;
      if (!parent) return;
      const doc = this.ownerDocument || documentObj;
      const ref = this.nextSibling;
      for (let i = 0; i < items.length; i++) {
        parent.insertBefore(toNode(items[i], doc), this);
      }
      parent.removeChild(this);
    },
    append(...items) {
      const doc = this.ownerDocument || documentObj;
      for (let i = 0; i < items.length; i++) this.appendChild(toNode(items[i], doc));
    },
    prepend(...items) {
      const doc = this.ownerDocument || documentObj;
      const ref = this.firstChild;
      for (let i = 0; i < items.length; i++) this.insertBefore(toNode(items[i], doc), ref);
    },
    replaceChildren(...items) {
      const doc = this.ownerDocument || documentObj;
      const kids = this.childNodes.slice();
      for (let i = 0; i < kids.length; i++) this.removeChild(kids[i]);
      for (let i = 0; i < items.length; i++) this.appendChild(toNode(items[i], doc));
    },
    insertAdjacentHTML(position, text) {
      const pos = String(position).toLowerCase();
      const temp = (this.ownerDocument || documentObj).createElement('div');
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
    hasChildNodes() {
      const id = nodeIdOf(this);
      return __native.childNodes(id).length > 0;
    },
    isSameNode(other) {
      return other === this;
    },
    isEqualNode(other) {
      if (!other || typeof other !== 'object' || typeof other.__nodeId !== 'number') return false;
      if (other === this) return true;
      const a = nodeIdOf(this);
      const b = nodeIdOf(other);
      const kind = nodeKindOf(a);
      if (kind !== nodeKindOf(b)) return false;
      if (kind === 1) {
        const tagA = String(__native.tagName(a) || '').toLowerCase();
        const tagB = String(__native.tagName(b) || '').toLowerCase();
        if (tagA !== tagB) return false;
        const namesA = __native.getAttributeNames(a);
        const namesB = __native.getAttributeNames(b);
        if (namesA.length !== namesB.length) return false;
        for (let i = 0; i < namesA.length; i++) {
          const name = String(namesA[i]);
          if (attrOrNull(__native.getAttribute(a, name)) !== attrOrNull(__native.getAttribute(b, name))) return false;
        }
      } else if (kind === 3 || kind === 4 || kind === 7 || kind === 8) {
        if ((this.nodeValue || '') !== (other.nodeValue || '')) return false;
      } else if (kind === 10) {
        if ((this.name || '') !== (other.name || '')) return false;
      }
      const kidsA = __native.childNodes(a);
      const kidsB = __native.childNodes(b);
      if (kidsA.length !== kidsB.length) return false;
      for (let i = 0; i < kidsA.length; i++) {
        if (!wrapNode(kidsA[i]).isEqualNode(wrapNode(kidsB[i]))) return false;
      }
      return true;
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
    normalize() {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind !== 1 && kind !== 9 && kind !== 11) return;
      const walk = function (node) {
        const kids = node.childNodes;
        let i = 0;
        while (i < kids.length) {
          const kid = kids[i];
          if (kid.nodeType === 3) {
            let text = kid.textContent || '';
            let j = i + 1;
            while (j < kids.length && kids[j].nodeType === 3) {
              text += kids[j].textContent || '';
              node.removeChild(kids[j]);
              kids.splice(j, 1);
            }
            if (text === '') {
              node.removeChild(kid);
              kids.splice(i, 1);
              continue;
            }
            if (text !== (kid.textContent || '')) kid.textContent = text;
            i++;
          } else {
            if (kid.nodeType === 1 || kid.nodeType === 11) walk(kid);
            i++;
          }
        }
      };
      walk(this);
    },
    compareDocumentPosition(other) {
      if (other === null || other === undefined || typeof other.__nodeId !== 'number') {
        throw new TypeError("Failed to execute 'compareDocumentPosition' on 'Node': parameter 1 is not of type 'Node'.");
      }
      const a = nodeIdOf(this);
      const b = other.__nodeId;
      if (a === b) return 0;
      if (typeof __native.compareDocumentPosition === 'function') {
        return Number(__native.compareDocumentPosition(a, b)) >>> 0;
      }
      return 1 | 32 | 4;
    },
    getRootNode(options) {
      const id = nodeIdOf(this);
      let root = treeRootId(id);
      if (options && typeof options === 'object' && options.composed) {
        let guard = 0;
        while (root >= 0 && isShadowRootId(root) && guard++ < 100) {
          const host = shadowHostId(root);
          if (host < 0) break;
          root = treeRootId(host);
        }
      }
      return root >= 0 ? wrapNode(root) : this;
    },
    cloneNode(deep) {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind === 9) {
        const docId = typeof __native.createDocument === 'function' ? Number(__native.createDocument()) : -1;
        if (docId < 0) throw new DOMException('Document cloning is not supported', 'NotSupportedError');
        const doc = wrapNode(docId);
        if (deep) {
          const kids = this.childNodes;
          for (let i = 0; i < kids.length; i++) {
            const c = cloneNodeInto(kids[i], doc, true);
            if (c) doc.appendChild(c);
          }
        }
        return doc;
      }
      const targetDoc = this.ownerDocument || documentObj;
      return cloneNodeInto(this, targetDoc, !!deep);
    },
    matches(selector) {
      if (selector === undefined || selector === null) return false;
      const id = nodeIdOf(this);
      if (!__native.isElement(id)) return false;
      if (typeof __native.matchesSelector === 'function') {
        return !!__native.matchesSelector(id, String(selector));
      }
      return selectorMatches(id, String(selector));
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
      if (selector === undefined || selector === null) return makeNodeList([]);
      const id = nodeIdOf(this);
      if (typeof __native.querySelectorAllIn === 'function') {
        return makeNodeList(__native.querySelectorAllIn(id, String(selector)).map(wrapNode));
      }
      return makeNodeList(querySelectorAllFromIds(__native.childNodes(id), String(selector)));
    },
    getElementsByTagNameFallback(tag) {
      const id = nodeIdOf(this), want = String(tag).trim().toLowerCase();
      const all = __native.querySelectorAll(want || '*'), out = [];
      for (let i = 0; i < all.length; i++) {
        let p = __native.parentNode(all[i]), g = 0;
        while (p >= 0 && g++ < 200000) {
          if (p === id) { out.push(wrapNode(all[i])); break; }
          p = __native.parentNode(p);
        }
      }
      return makeHTMLCollection(out);
    },
    getElementsByTagName(tag) {
      const id = nodeIdOf(this);
      if (typeof __native.getElementsByTagNameIn === 'function') {
        return makeHTMLCollection(__native.getElementsByTagNameIn(id, String(tag)).map(wrapNode));
      }
      return this.getElementsByTagNameFallback(tag);
    },
    getElementsByClassName(cls) {
      const id = nodeIdOf(this);
      if (typeof __native.getElementsByClassNameIn === 'function') {
        return makeHTMLCollection(__native.getElementsByClassNameIn(id, String(cls)).map(wrapNode));
      }
      const want = String(cls).trim().split(/\s+/).filter(Boolean);
      if (want.length === 0) return makeHTMLCollection([]);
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
      return makeHTMLCollection(out);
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
      setAttributeById(id, key, String(value));
      if (this instanceof HTMLCanvasElement && this.__context2d &&
          (key.toLowerCase() === 'width' || key.toLowerCase() === 'height')) {
        this.__context2d._ensureSize();
      }
    },
    removeAttribute(name) {
      const id = nodeIdOf(this);
      if (name === undefined || name === null) return;
      const key = String(name);
      removeAttributeById(id, key);
      if (this instanceof HTMLCanvasElement && this.__context2d &&
          (key.toLowerCase() === 'width' || key.toLowerCase() === 'height')) {
        this.__context2d._ensureSize();
      }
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
        composed: true,
        clientX: 0,
        clientY: 0,
        button: 0,
      });
      const prevented = dispatchEventObject(this, event, false);
      if (!prevented && typeof __native.elementClick === 'function') {
        __native.elementClick(nodeIdOf(this));
      }
    },
    animate(keyframes, options) {
      const effect = new KeyframeEffect(this, keyframes, options);
      const animation = new Animation(effect, documentTimeline);
      animation.play();
      return animation;
    },
    getAnimations() {
      return [];
    },
    toString() {
      const id = nodeIdOf(this);
      const kind = nodeKindOf(id);
      if (kind === 9) return '[object HTMLDocument]';
      if (kind === 11) return '[object DocumentFragment]';
      const t = __native.tagName(id);
      if (t === undefined || t === null) return this.textContent || '';
      return '[object ' + String(t).toUpperCase() + 'Element]';
    },
  };

  function cloneNodeInto(node, targetDoc, deep) {
    const id = nodeIdOf(node);
    const kind = nodeKindOf(id);
    if (kind === 3) return targetDoc.createTextNode(node.textContent || '');
    if (kind === 8) {
      if (typeof targetDoc.createComment === 'function') {
        return targetDoc.createComment(node.textContent || '');
      }
      return null;
    }
    if (kind === 11) {
      const frag = targetDoc.createDocumentFragment();
      if (deep) {
        const kids = node.childNodes;
        for (let i = 0; i < kids.length; i++) {
          const c = cloneNodeInto(kids[i], targetDoc, true);
          if (c) frag.appendChild(c);
        }
      }
      return frag;
    }
    if (kind === 1) {
      const tag = __native.tagName(id);
      const ns = node.namespaceURI;
      const clone = ns && ns !== 'http://www.w3.org/1999/xhtml'
        ? targetDoc.createElementNS(ns, String(tag))
        : targetDoc.createElement(String(tag));
      const cloneId = nodeIdOf(clone);
      const names = __native.getAttributeNames(id);
      for (let i = 0; i < names.length; i++) {
        const name = String(names[i]);
        const value = __native.getAttribute(id, name);
        if (value !== undefined && value !== null) {
          setAttributeById(cloneId, name, String(value));
        }
      }
      if (deep) {
        if (String(tag).toLowerCase() === 'template' && typeof __native.templateContent === 'function') {
          const srcContentId = Number(__native.templateContent(id));
          const dstContentId = Number(__native.templateContent(cloneId));
          if (srcContentId >= 0 && dstContentId >= 0) {
            const dstContent = wrapNode(dstContentId);
            const srcContent = wrapNode(srcContentId);
            const kids = srcContent.childNodes;
            for (let i = 0; i < kids.length; i++) {
              const c = cloneNodeInto(kids[i], targetDoc, true);
              if (c) dstContent.appendChild(c);
            }
          }
        } else {
          const kids = node.childNodes;
          for (let i = 0; i < kids.length; i++) {
            const c = cloneNodeInto(kids[i], targetDoc, true);
            if (c) clone.appendChild(c);
          }
        }
      }
      return clone;
    }
    return null;
  }

  function Node() {
    throw new TypeError('Illegal constructor');
  }
  Object.setPrototypeOf(NODE_PROTO, EventTarget.prototype);
  Object.defineProperty(NODE_PROTO, 'constructor', {
    value: Node, writable: true, enumerable: false, configurable: true,
  });
  Node.prototype = NODE_PROTO;
  Node.ELEMENT_NODE = 1;
  Node.TEXT_NODE = 3;
  Node.COMMENT_NODE = 8;
  Node.DOCUMENT_NODE = 9;
  Node.DOCUMENT_TYPE_NODE = 10;
  Node.DOCUMENT_FRAGMENT_NODE = 11;
  Node.DOCUMENT_POSITION_DISCONNECTED = 1;
  Node.DOCUMENT_POSITION_PRECEDING = 2;
  Node.DOCUMENT_POSITION_FOLLOWING = 4;
  Node.DOCUMENT_POSITION_CONTAINS = 8;
  Node.DOCUMENT_POSITION_CONTAINED_BY = 16;
  Node.DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC = 32;
  Object.assign(NODE_PROTO, {
    ELEMENT_NODE: 1, TEXT_NODE: 3, COMMENT_NODE: 8, DOCUMENT_NODE: 9,
    DOCUMENT_TYPE_NODE: 10, DOCUMENT_FRAGMENT_NODE: 11,
    DOCUMENT_POSITION_DISCONNECTED: 1, DOCUMENT_POSITION_PRECEDING: 2,
    DOCUMENT_POSITION_FOLLOWING: 4, DOCUMENT_POSITION_CONTAINS: 8,
    DOCUMENT_POSITION_CONTAINED_BY: 16,
    DOCUMENT_POSITION_IMPLEMENTATION_SPECIFIC: 32,
  });

  function Element() {
    throw new TypeError('Illegal constructor');
  }
  Element.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(Element.prototype, 'constructor', {
    value: Element, writable: true, enumerable: false, configurable: true,
  });
  // Expose Element/ParentNode methods as own properties on Element.prototype
  // (the Web IDL interface shape; ShadyDOM/ShadyCSS capture native methods
  // with Object.getOwnPropertyDescriptor(Element.prototype, name)).
  function installOwnDescriptors(target, source, names) {
    for (let i = 0; i < names.length; i++) {
      const name = names[i];
      if (Object.prototype.hasOwnProperty.call(target, name)) continue;
      const desc = Object.getOwnPropertyDescriptor(source, name);
      if (desc) Object.defineProperty(target, name, desc);
    }
  }
  installOwnDescriptors(Element.prototype, NODE_PROTO, [
    'getAttribute', 'getAttributeNames', 'setAttribute', 'removeAttribute',
    'toggleAttribute', 'hasAttribute', 'append', 'prepend', 'replaceChildren',
    'insertAdjacentHTML', 'insertAdjacentElement', 'querySelector',
    'querySelectorAll', 'getElementsByTagName', 'getElementsByClassName',
    'matches', 'closest', 'click', 'innerHTML', 'className', 'id', 'slot',
    'children', 'firstElementChild', 'lastElementChild', 'childElementCount',
    'previousElementSibling', 'nextElementSibling', 'style', 'dataset',
  ]);

  function Attr() {
    throw new TypeError('Illegal constructor');
  }
  Attr.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(Attr.prototype, 'constructor', {
    value: Attr, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(Attr.prototype, {
    nodeType: {
      configurable: true, enumerable: true,
      get: function () { return 2; },
    },
    name: {
      configurable: true, enumerable: true,
      get: function () { return this._name; },
    },
    nodeName: {
      configurable: true, enumerable: true,
      get: function () { return this._name; },
    },
    localName: {
      configurable: true, enumerable: true,
      get: function () { return this._name; },
    },
    prefix: {
      configurable: true, enumerable: true,
      get: function () { return null; },
    },
    namespaceURI: {
      configurable: true, enumerable: true,
      get: function () { return null; },
    },
    value: {
      configurable: true, enumerable: true,
      get: function () {
        if (this._ownerId >= 0 && typeof __native.getAttribute === 'function') {
          const current = attrOrNull(__native.getAttribute(this._ownerId, this._name));
          if (current !== null) return current;
        }
        return this._value === undefined ? '' : String(this._value);
      },
      set: function (value) {
        const next = String(value);
        this._value = next;
        if (this._ownerId >= 0) setAttributeById(this._ownerId, this._name, next);
      },
    },
    nodeValue: {
      configurable: true, enumerable: true,
      get: function () { return this.value; },
      set: function (value) { this.value = value; },
    },
    ownerElement: {
      configurable: true, enumerable: true,
      get: function () {
        if (this._ownerId < 0) return null;
        const owner = wrapNode(this._ownerId);
        return owner && owner.nodeType === 1 ? owner : null;
      },
    },
    specified: {
      configurable: true, enumerable: true,
      get: function () { return true; },
    },
  });

  function makeAttrObject(ownerId, name, value) {
    const attr = Object.create(Attr.prototype);
    defineHidden(attr, '_name', String(name), false);
    defineHidden(attr, '_ownerId', ownerId, false);
    defineHidden(attr, '_value', value === undefined || value === null ? '' : String(value), true);
    return attr;
  }

  function makeAttributes(ownerId) {
    const list = [];
    const names = typeof __native.getAttributeNames === 'function'
      ? __native.getAttributeNames(ownerId)
      : [];
    for (let i = 0; i < names.length; i++) {
      const name = String(names[i]);
      const value = attrOrNull(__native.getAttribute(ownerId, name));
      if (value !== null) list.push(makeAttrObject(ownerId, name, value));
    }
    for (let i = 0; i < list.length; i++) defineHidden(list[i], '_list', list, false);
    Object.defineProperty(list, 'item', {
      configurable: true, enumerable: false,
      value: function (index) {
        const i = Number(index);
        return i >= 0 && i < this.length ? this[i] : null;
      },
    });
    Object.defineProperty(list, 'getNamedItem', {
      configurable: true, enumerable: false,
      value: function (name) {
        const want = String(name);
        for (let i = 0; i < this.length; i++) {
          if (this[i].name === want) return this[i];
        }
        const lower = want.toLowerCase();
        for (let i = 0; i < this.length; i++) {
          if (this[i].name.toLowerCase() === lower) return this[i];
        }
        return null;
      },
    });
    Object.defineProperty(list, 'removeNamedItem', {
      configurable: true, enumerable: false,
      value: function (name) {
        const attr = this.getNamedItem(name);
        if (!attr) throw new DOMException("Failed to execute 'removeNamedItem': No item with name '" + String(name) + "' was found.", 'NotFoundError');
        removeAttributeById(ownerId, attr.name);
        const idx = this.indexOf(attr);
        if (idx >= 0) this.splice(idx, 1);
        return attr;
      },
    });
    return list;
  }

  function HTMLElement() {
    if (!new.target) {
      throw new TypeError("Failed to construct 'HTMLElement': Please use the 'new' operator.");
    }
    if (constructionStack.length > 0) {
      const target = constructionStack.pop();
      if (target) return target;
    }
    let name = customElementConstructors.get(new.target);
    if (!name) {
      let proto = Object.getPrototypeOf(new.target);
      let guard = 0;
      while (proto && guard++ < 64) {
        if (customElementConstructors.has(proto)) {
          name = customElementConstructors.get(proto);
          break;
        }
        proto = Object.getPrototypeOf(proto);
      }
    }
    if (!name) throw new TypeError('Illegal constructor');
    const id = typeof __native.createElementIn === 'function'
      ? Number(__native.createElementIn(DOCUMENT_TARGET, name))
      : Number(__native.createElement(name));
    const wrapper = Object.create(new.target.prototype);
    defineHidden(wrapper, '__nodeId', id, false);
    defineHidden(wrapper, '__ceState', 'defined', true);
    nodeCache.set(id, wrapper);
    if (__native.markDefined) __native.markDefined(id);
    return wrapper;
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
  Object.defineProperty(HTMLTemplateElement.prototype, 'content', {
    configurable: true, enumerable: true,
    get: function () {
      const id = nodeIdOf(this);
      if (typeof __native.templateContent === 'function') {
        const contentId = Number(__native.templateContent(id));
        if (contentId >= 0) return wrapNode(contentId);
      }
      return null;
    },
  });
  if (!Object.prototype.hasOwnProperty.call(HTMLTemplateElement.prototype, 'innerHTML')) {
    Object.defineProperty(
      HTMLTemplateElement.prototype,
      'innerHTML',
      Object.getOwnPropertyDescriptor(NODE_PROTO, 'innerHTML')
    );
  }
  Object.defineProperties(HTMLDialogElement.prototype, {
    returnValue: {
      configurable: true, enumerable: true,
      get: function () { return this.__returnValue === undefined ? '' : String(this.__returnValue); },
      set: function (value) { defineHidden(this, '__returnValue', String(value), true); },
    },
    show: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        if (this.hasAttribute('open') && this.__modal === true) {
          throw new DOMException("Failed to execute 'show' on 'HTMLDialogElement': The dialog is already open as a modal dialog.", 'InvalidStateError');
        }
        defineHidden(this, '__modal', false, true);
        this.setAttribute('open', '');
      },
    },
    showModal: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        if (this.hasAttribute('open')) {
          throw new DOMException("Failed to execute 'showModal' on 'HTMLDialogElement': The dialog is already open.", 'InvalidStateError');
        }
        this.setAttribute('open', '');
        defineHidden(this, '__modal', true, true);
      },
    },
    close: {
      configurable: true, writable: true, enumerable: true,
      value: function (returnValue) {
        if (returnValue !== undefined) defineHidden(this, '__returnValue', String(returnValue), true);
        if (!this.hasAttribute('open')) return;
        this.removeAttribute('open');
        defineHidden(this, '__modal', false, true);
        dispatchEventObject(this, new Event('close', { bubbles: false, cancelable: false }), false);
      },
    },
  });

  // ---- Forms, controls and validation ----

  function formControlTag(el) {
    return el && typeof el === 'object' ? String(el.tagName || '').toLowerCase() : '';
  }

  function formControlInputType(el) {
    const tag = formControlTag(el);
    if (tag !== 'input') return tag;
    const raw = el.getAttribute('type');
    if (raw === null || raw === undefined || String(raw).trim() === '') return 'text';
    return String(raw).trim().toLowerCase();
  }

  function isFormListedElement(el) {
    const tag = formControlTag(el);
    return tag === 'input' || tag === 'select' || tag === 'textarea' ||
      tag === 'button' || tag === 'fieldset' || tag === 'object' || tag === 'output';
  }

  function owningFormOfControl(el) {
    if (!el || typeof el !== 'object' || typeof el.__nodeId !== 'number') return null;
    const attr = el.getAttribute('form');
    if (attr !== null && attr !== '') {
      const root = typeof el.getRootNode === 'function' ? el.getRootNode() : documentObj;
      const target = root && typeof root.getElementById === 'function' ? root.getElementById(attr) : null;
      if (target && formControlTag(target) === 'form') return target;
      return null;
    }
    let cur = el.parentElement;
    let guard = 0;
    while (cur && guard++ < 100000) {
      if (formControlTag(cur) === 'form') return cur;
      cur = cur.parentElement;
    }
    return null;
  }

  function formControlElements(form) {
    if (!form || typeof form !== 'object' || typeof form.__nodeId !== 'number') return [];
    const out = [];
    const seen = new Set();
    const formId = form.__nodeId;
    const add = function (el) {
      if (!isFormListedElement(el)) return;
      const owner = owningFormOfControl(el);
      if (!owner || owner.__nodeId !== formId) return;
      const key = el.__nodeId;
      if (seen.has(key)) return;
      seen.add(key);
      out.push(el);
    };
    if (typeof form.querySelectorAll === 'function') {
      const descendants = form.querySelectorAll('input, select, textarea, button, fieldset, object, output');
      for (let i = 0; i < descendants.length; i++) add(descendants[i]);
    }
    const id = form.getAttribute('id');
    if (id) {
      const root = typeof form.getRootNode === 'function' ? form.getRootNode() : documentObj;
      if (root && typeof root.querySelectorAll === 'function') {
        const externals = root.querySelectorAll('[form]');
        for (let i = 0; i < externals.length; i++) {
          if (externals[i].getAttribute('form') === id) add(externals[i]);
        }
      }
    }
    return out;
  }

  function namedControlInList(controls, name) {
    const want = String(name);
    let radio = null;
    for (let i = 0; i < controls.length; i++) {
      const el = controls[i];
      if (el.getAttribute('name') === want) {
        const tag = formControlTag(el);
        const type = tag === 'input' ? formControlInputType(el) : '';
        if (tag === 'input' && type === 'radio') {
          if (!radio) radio = el;
        } else {
          return el;
        }
      }
    }
    if (radio) return radio;
    for (let i = 0; i < controls.length; i++) {
      if (controls[i].id === want) return controls[i];
    }
    return null;
  }

  function formNamedControl(form, name) {
    if (!form || typeof name !== 'string' || name === '' ||
        name === 'length' || name === 'elements' || name === 'item' || name === 'namedItem') {
      return null;
    }
    return namedControlInList(formControlElements(form), name);
  }

  function makeFormElementsCollection(form) {
    const controls = formControlElements(form);
    const base = controls.slice();
    Object.defineProperty(base, 'item', {
      configurable: true, enumerable: false,
      value: function (index) {
        const i = Number(index) | 0;
        return i >= 0 && i < this.length ? this[i] : null;
      },
    });
    Object.defineProperty(base, 'namedItem', {
      configurable: true, enumerable: false,
      value: function (name) {
        return namedControlInList(controls, name);
      },
    });
    return new Proxy(base, {
      get(target, prop, receiver) {
        if (typeof prop === 'string' && !(prop in target) && !/^\d+$/.test(prop)) {
          const found = namedControlInList(controls, prop);
          if (found) return found;
        }
        return Reflect.get(target, prop, receiver);
      },
      has(target, prop) {
        if (typeof prop === 'string' && !(prop in target) && namedControlInList(controls, prop)) {
          return true;
        }
        return Reflect.has(target, prop);
      },
    });
  }

  function formControlIsBarred(el) {
    const tag = formControlTag(el);
    const type = formControlInputType(el);
    if (tag === 'button' || tag === 'fieldset' || tag === 'object' || tag === 'output') return true;
    if (tag === 'input' && (type === 'hidden' || type === 'submit' || type === 'reset' ||
        type === 'button' || type === 'image' || type === 'file')) {
      return true;
    }
    if (el.hasAttribute('disabled')) return true;
    if (typeof el.matches === 'function') {
      try {
        if (el.matches(':disabled')) return true;
      } catch (_e) {
        // ignore selector engine limitations
      }
    }
    return false;
  }

  function radioGroupChecked(el) {
    if (el.checked) return true;
    const name = el.getAttribute('name');
    if (!name) return false;
    const form = owningFormOfControl(el);
    let candidates = [];
    if (form) {
      candidates = formControlElements(form);
    } else {
      const root = typeof el.getRootNode === 'function' ? el.getRootNode() : documentObj;
      if (root && typeof root.querySelectorAll === 'function') {
        candidates = root.querySelectorAll('input[type="radio"]');
      }
    }
    for (let i = 0; i < candidates.length; i++) {
      const other = candidates[i];
      if (other === el || formControlInputType(other) !== 'radio') continue;
      if (other.getAttribute('name') !== name) continue;
      if (owningFormOfControl(other) !== form) continue;
      if (other.checked) return true;
    }
    return false;
  }

  function computeControlValidity(el) {
    const out = {
      valueMissing: false,
      typeMismatch: false,
      patternMismatch: false,
      rangeUnderflow: false,
      rangeOverflow: false,
      stepMismatch: false,
      badInput: false,
      tooLong: false,
      tooShort: false,
      customError: false,
      valid: true,
    };
    if (!el || typeof el !== 'object' || typeof el.__nodeId !== 'number') return out;
    if (formControlIsBarred(el)) return out;
    const tag = formControlTag(el);
    if (tag !== 'input' && tag !== 'select' && tag !== 'textarea') return out;
    const type = formControlInputType(el);
    let value = '';
    if (tag === 'input') {
      if (type === 'checkbox' || type === 'radio') {
        value = '';
      } else {
        value = String(el.value === undefined || el.value === null ? '' : el.value);
      }
    } else {
      value = String(el.value === undefined || el.value === null ? '' : el.value);
    }
    if (el.hasAttribute('required')) {
      if (tag === 'input' && type === 'checkbox') {
        if (!el.checked) out.valueMissing = true;
      } else if (tag === 'input' && type === 'radio') {
        if (!radioGroupChecked(el)) out.valueMissing = true;
      } else if (value === '') {
        out.valueMissing = true;
      }
    }
    if (tag === 'input' && type === 'email' && value !== '') {
      if (!/^[^\s@]+@[^\s@]+\.[^\s@]+$/.test(value)) out.typeMismatch = true;
    }
    if (tag === 'input' && type === 'url' && value !== '') {
      if (!/^[A-Za-z][A-Za-z0-9+.-]*:/.test(value)) out.typeMismatch = true;
    }
    const pattern = el.getAttribute('pattern');
    if (pattern !== null && pattern !== undefined && pattern !== '' && value !== '') {
      try {
        const re = new RegExp('^(?:' + pattern + ')$');
        if (!re.test(value)) out.patternMismatch = true;
      } catch (_e) {
        // Invalid patterns do not constrain the value.
      }
    }
    if (tag === 'input' && (type === 'number' || type === 'range') && value !== '') {
      const number = Number(value);
      if (isFinite(number)) {
        const min = el.getAttribute('min');
        const max = el.getAttribute('max');
        const minValue = min === null || min === undefined || min === '' ? NaN : parseFloat(min);
        const maxValue = max === null || max === undefined || max === '' ? NaN : parseFloat(max);
        if (isFinite(minValue) && number < minValue) out.rangeUnderflow = true;
        if (isFinite(maxValue) && number > maxValue) out.rangeOverflow = true;
      }
    }
    if (el.__customValidity) out.customError = true;
    out.valid = !(out.valueMissing || out.typeMismatch || out.patternMismatch ||
      out.rangeUnderflow || out.rangeOverflow || out.stepMismatch || out.badInput ||
      out.tooLong || out.tooShort || out.customError);
    return out;
  }

  function dispatchInvalidEvent(el) {
    const event = new Event('invalid', { bubbles: false, cancelable: true });
    event.isTrusted = true;
    dispatchEventObject(el, event, true);
  }

  function checkFormControlValidity(el) {
    const validity = computeControlValidity(el);
    if (!validity.valid) dispatchInvalidEvent(el);
    return validity.valid;
  }

  function formAggregateValidity(form) {
    const controls = formControlElements(form);
    const out = {
      valueMissing: false,
      typeMismatch: false,
      patternMismatch: false,
      rangeUnderflow: false,
      rangeOverflow: false,
      stepMismatch: false,
      badInput: false,
      tooLong: false,
      tooShort: false,
      customError: false,
      valid: true,
    };
    for (let i = 0; i < controls.length; i++) {
      const v = computeControlValidity(controls[i]);
      if (v.valid) continue;
      out.valid = false;
      out.valueMissing = out.valueMissing || v.valueMissing;
      out.typeMismatch = out.typeMismatch || v.typeMismatch;
      out.patternMismatch = out.patternMismatch || v.patternMismatch;
      out.rangeUnderflow = out.rangeUnderflow || v.rangeUnderflow;
      out.rangeOverflow = out.rangeOverflow || v.rangeOverflow;
      out.stepMismatch = out.stepMismatch || v.stepMismatch;
      out.badInput = out.badInput || v.badInput;
      out.tooLong = out.tooLong || v.tooLong;
      out.tooShort = out.tooShort || v.tooShort;
      out.customError = out.customError || v.customError;
    }
    return out;
  }

  function formCheckValidity(form) {
    const controls = formControlElements(form);
    let valid = true;
    for (let i = 0; i < controls.length; i++) {
      if (!checkFormControlValidity(controls[i])) valid = false;
    }
    return valid;
  }

  function formReportValidity(form) {
    const controls = formControlElements(form);
    let valid = true;
    let firstInvalid = null;
    for (let i = 0; i < controls.length; i++) {
      if (!checkFormControlValidity(controls[i])) {
        valid = false;
        if (!firstInvalid) firstInvalid = controls[i];
      }
    }
    if (firstInvalid && typeof firstInvalid.focus === 'function') {
      try { firstInvalid.focus(); } catch (_e) { /* ignore */ }
    }
    return valid;
  }

  Object.defineProperties(HTMLFormElement.prototype, {
    elements: {
      configurable: true, enumerable: true,
      get: function () { return makeFormElementsCollection(this); },
    },
    length: {
      configurable: true, enumerable: true,
      get: function () { return formControlElements(this).length; },
    },
    submit: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        if (typeof __native.formSubmit === 'function') {
          __native.formSubmit(nodeIdOf(this), -1);
        }
      },
    },
    requestSubmit: {
      configurable: true, writable: true, enumerable: true,
      value: function (submitter) {
        let submitterId = -1;
        if (submitter !== undefined && submitter !== null) {
          if (!submitter || submitter.nodeType !== 1) {
            throw new TypeError("Failed to execute 'requestSubmit' on 'HTMLFormElement': parameter 1 is not of type 'HTMLElement'.");
          }
          const tag = formControlTag(submitter);
          const type = formControlInputType(submitter);
          const isSubmit = (tag === 'button' && (submitter.getAttribute('type') || 'submit').toLowerCase() === 'submit') ||
            (tag === 'input' && (type === 'submit' || type === 'image'));
          if (!isSubmit || owningFormOfControl(submitter) !== this) {
            throw new DOMException("Failed to execute 'requestSubmit' on 'HTMLFormElement': The specified element is not a submit button for the form.", 'NotFoundError');
          }
          submitterId = nodeIdOf(submitter);
        }
        if (!this.noValidate && !formReportValidity(this)) return;
        const event = new Event('submit', { bubbles: true, cancelable: true });
        event.isTrusted = true;
        if (dispatchEventObject(this, event, true)) return;
        if (typeof __native.formSubmit === 'function') {
          __native.formSubmit(nodeIdOf(this), submitterId);
        }
      },
    },
    reset: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const event = new Event('reset', { bubbles: true, cancelable: true });
        event.isTrusted = true;
        if (dispatchEventObject(this, event, true)) return;
        if (typeof __native.formReset === 'function') {
          __native.formReset(nodeIdOf(this));
        }
      },
    },
    checkValidity: {
      configurable: true, writable: true, enumerable: true,
      value: function () { return formCheckValidity(this); },
    },
    reportValidity: {
      configurable: true, writable: true, enumerable: true,
      value: function () { return formReportValidity(this); },
    },
    validity: {
      configurable: true, enumerable: true,
      get: function () { return formAggregateValidity(this); },
    },
  });

  Object.defineProperties(HTMLElement.prototype, {
    form: {
      configurable: true, enumerable: true,
      get: function () { return owningFormOfControl(this); },
    },
    validity: {
      configurable: true, enumerable: true,
      get: function () { return computeControlValidity(this); },
    },
    validationMessage: {
      configurable: true, enumerable: true,
      get: function () {
        const validity = computeControlValidity(this);
        if (validity.valid) return '';
        if (this.__customValidity) return String(this.__customValidity);
        if (validity.valueMissing) return 'Please fill out this field.';
        if (validity.typeMismatch) return 'Please enter a valid value.';
        if (validity.patternMismatch) return 'Please match the requested format.';
        if (validity.rangeUnderflow) return 'Value is below the minimum.';
        if (validity.rangeOverflow) return 'Value is above the maximum.';
        return 'Invalid value.';
      },
    },
    willValidate: {
      configurable: true, enumerable: true,
      get: function () { return !formControlIsBarred(this); },
    },
    checkValidity: {
      configurable: true, writable: true, enumerable: true,
      value: function () { return checkFormControlValidity(this); },
    },
    reportValidity: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const valid = checkFormControlValidity(this);
        if (!valid && typeof this.focus === 'function') {
          try { this.focus(); } catch (_e) { /* ignore */ }
        }
        return valid;
      },
    },
    setCustomValidity: {
      configurable: true, writable: true, enumerable: true,
      value: function (message) { defineHidden(this, '__customValidity', String(message), true); },
    },
  });
  Object.defineProperty(HTMLInputElement.prototype, 'type', {
    configurable: true, enumerable: true,
    get: function () {
      const raw = this.getAttribute('type');
      if (raw === null || raw === undefined || String(raw).trim() === '') return 'text';
      return String(raw).trim().toLowerCase();
    },
    set: function (value) { this.setAttribute('type', String(value)); },
  });
  Object.defineProperties(HTMLSlotElement.prototype, {
    assignedNodes: {
      configurable: true, writable: true, enumerable: true,
      value: function (options) {
        const id = nodeIdOf(this);
        const flatten = !!(options && typeof options === 'object' && options.flatten);
        const out = [];
        collectSlotAssignedIds(id, flatten, 0, out);
        return out.map(wrapNode);
      },
    },
    assignedElements: {
      configurable: true, writable: true, enumerable: true,
      value: function (options) {
        const id = nodeIdOf(this);
        const flatten = !!(options && typeof options === 'object' && options.flatten);
        const out = [];
        collectSlotAssignedIds(id, flatten, 0, out);
        return out.filter(function (nodeId) { return __native.isElement(nodeId); }).map(wrapNode);
      },
    },
  });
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

  function elementRectOf(node) {
    if (!node || typeof node.__nodeId !== 'number') return null;
    const raw = __native.nodeRect(node.__nodeId);
    if (!raw || raw.length < 4) return null;
    return { x: Number(raw[0]) || 0, y: Number(raw[1]) || 0, width: Number(raw[2]) || 0, height: Number(raw[3]) || 0 };
  }

  function elementContentRectOf(node) {
    if (!node || typeof node.__nodeId !== 'number') return null;
    const raw = __native.nodeContentRect(node.__nodeId);
    if (!raw || raw.length < 4) return null;
    return { x: Number(raw[0]) || 0, y: Number(raw[1]) || 0, width: Number(raw[2]) || 0, height: Number(raw[3]) || 0 };
  }

  function elementPaddingPx(node) {
    try {
      const style = getComputedStyleFn(node);
      return {
        left: parseFloat(style.paddingLeft) || 0,
        right: parseFloat(style.paddingRight) || 0,
        top: parseFloat(style.paddingTop) || 0,
        bottom: parseFloat(style.paddingBottom) || 0,
      };
    } catch (_e) {
      return { left: 0, right: 0, top: 0, bottom: 0 };
    }
  }

  function isScrollingElement(node) {
    if (!node || node.nodeType !== 1) return false;
    const doc = node.ownerDocument;
    if (!doc) return false;
    return node === doc.documentElement || node === doc.body;
  }

  function elementScrollOffset(node) {
    if (typeof __native.elementScrollOffset === 'function') {
      const raw = __native.elementScrollOffset(nodeIdOf(node));
      if (raw && raw.length >= 2) {
        const x = Number(raw[0]);
        const y = Number(raw[1]);
        return { x: isFinite(x) ? x : 0, y: isFinite(y) ? y : 0 };
      }
    }
    return { x: Number(node.__scrollLeft) || 0, y: Number(node.__scrollTop) || 0 };
  }

  function scrollIntoViewAlignment(options) {
    let block = 'start';
    let inline = 'nearest';
    if (options === false) block = 'end';
    else if (options && typeof options === 'object') {
      if (options.block !== undefined) block = String(options.block);
      if (options.inline !== undefined) inline = String(options.inline);
    }
    return { block: block, inline: inline };
  }

  function elementScrollCoordinates(node, args, relative) {
    let left;
    let top;
    if (args.length >= 2 && (typeof args[0] !== 'object' || args[0] === null)) {
      left = Number(args[0]);
      top = Number(args[1]);
    } else if (args[0] && typeof args[0] === 'object') {
      if (args[0].left !== undefined) left = Number(args[0].left);
      if (args[0].top !== undefined) top = Number(args[0].top);
    }
    const hasLeft = left !== undefined && isFinite(left);
    const hasTop = top !== undefined && isFinite(top);
    if (isScrollingElement(node)) {
      if (relative) {
        __native.scrollBy(hasLeft ? left : 0, hasTop ? top : 0);
      } else {
        const currentX = Number(__native.scrollX()) || 0;
        const currentY = Number(__native.scrollY()) || 0;
        __native.scrollTo(hasLeft ? left : currentX, hasTop ? top : currentY);
      }
      return;
    }
    if (typeof __native.elementScrollTo === 'function') {
      const id = nodeIdOf(node);
      if (relative) {
        __native.elementScrollBy(id, hasLeft ? left : 0, hasTop ? top : 0);
      } else {
        const current = elementScrollOffset(node);
        __native.elementScrollTo(id, hasLeft ? left : current.x, hasTop ? top : current.y);
      }
      return;
    }
    const current = elementScrollOffset(node);
    if (relative) {
      node.__scrollLeft = current.x + (hasLeft ? left : 0);
      node.__scrollTop = current.y + (hasTop ? top : 0);
    } else {
      node.__scrollLeft = hasLeft ? left : current.x;
      node.__scrollTop = hasTop ? top : current.y;
    }
  }

  Object.defineProperties(Element.prototype, {
    attributes: {
      configurable: true, enumerable: true,
      get: function () {
        return makeAttributes(nodeIdOf(this));
      },
    },
    getAttributeNode: {
      configurable: true, writable: true, enumerable: true,
      value: function (name) {
        if (name === undefined || name === null) return null;
        const id = nodeIdOf(this);
        const key = String(name);
        const value = attrOrNull(__native.getAttribute(id, key));
        return value === null ? null : makeAttrObject(id, key, value);
      },
    },
    setAttributeNode: {
      configurable: true, writable: true, enumerable: true,
      value: function (attr) {
        if (!attr || typeof attr.name !== 'string') {
          throw new TypeError("Failed to execute 'setAttributeNode' on 'Element': parameter 1 is not of type 'Attr'.");
        }
        const id = nodeIdOf(this);
        setAttributeById(id, attr.name, attr.value === undefined ? '' : String(attr.value));
        return null;
      },
    },
    removeAttributeNode: {
      configurable: true, writable: true, enumerable: true,
      value: function (attr) {
        if (!attr || typeof attr.name !== 'string') {
          throw new TypeError("Failed to execute 'removeAttributeNode' on 'Element': parameter 1 is not of type 'Attr'.");
        }
        const id = nodeIdOf(this);
        const key = String(attr.name);
        if (attrOrNull(__native.getAttribute(id, key)) === null) {
          throw new DOMException("Failed to execute 'removeAttributeNode' on 'Element': The node provided is not an attribute of this element.", 'NotFoundError');
        }
        removeAttributeById(id, key);
        if (attr._list && typeof attr._list.indexOf === 'function') {
          const idx = attr._list.indexOf(attr);
          if (idx >= 0) attr._list.splice(idx, 1);
        }
        return attr;
      },
    },
    attachShadow: {
      configurable: true, writable: true, enumerable: true,
      value: function (init) {
        if (init === null || init === undefined || typeof init !== 'object') {
          throw new TypeError("Failed to execute 'attachShadow' on 'Element': parameter 1 is not of type 'ShadowRootInit'.");
        }
        const mode = init.mode;
        if (mode !== 'open' && mode !== 'closed') {
          throw new TypeError("Failed to execute 'attachShadow' on 'Element': The provided value '" + String(mode) + "' is not a valid enum value of type ShadowRootMode.");
        }
        const id = nodeIdOf(this);
        const rootId = typeof __native.attachShadow === 'function'
          ? Number(__native.attachShadow(id, mode))
          : -1;
        if (rootId < 0) {
          throw new DOMException("Failed to execute 'attachShadow' on 'Element': Shadow root cannot be created on this host.", 'NotSupportedError');
        }
        const root = wrapNode(rootId);
        defineHidden(root, '__delegatesFocus', !!init.delegatesFocus, true);
        defineHidden(root, '__slotAssignment', init.slotAssignment === 'manual' ? 'manual' : 'named', true);
        defineHidden(root, '__clonable', !!init.clonable, true);
        defineHidden(root, '__serializable', !!init.serializable, true);
        scheduleSlotRefresh();
        return root;
      },
    },
    shadowRoot: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        if (typeof __native.shadowRoot !== 'function') return null;
        const root = Number(__native.shadowRoot(id));
        return root >= 0 ? wrapNode(root) : null;
      },
    },
    assignedSlot: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        const slot = assignedSlotId(id);
        return slot >= 0 ? wrapNode(slot) : null;
      },
    },
    offsetParent: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        if (id < 0) return null;
        let cur = this.parentElement;
        while (cur) {
          const style = getComputedStyleFn(cur);
          const position = style.position;
          if (position && position !== 'static') return cur;
          cur = cur.parentElement;
        }
        return null;
      },
    },
    offsetWidth: {
      configurable: true, enumerable: true,
      get: function () {
        const rect = elementRectOf(this);
        return rect ? Math.round(rect.width) : 0;
      },
    },
    offsetHeight: {
      configurable: true, enumerable: true,
      get: function () {
        const rect = elementRectOf(this);
        return rect ? Math.round(rect.height) : 0;
      },
    },
    offsetLeft: {
      configurable: true, enumerable: true,
      get: function () {
        const rect = elementRectOf(this);
        if (!rect) return 0;
        const parent = this.offsetParent;
        const prect = parent ? elementRectOf(parent) : null;
        return Math.round(rect.x - (prect ? prect.x : 0));
      },
    },
    offsetTop: {
      configurable: true, enumerable: true,
      get: function () {
        const rect = elementRectOf(this);
        if (!rect) return 0;
        const parent = this.offsetParent;
        const prect = parent ? elementRectOf(parent) : null;
        return Math.round(rect.y - (prect ? prect.y : 0));
      },
    },
    clientWidth: {
      configurable: true, enumerable: true,
      get: function () {
        if (getComputedStyleFn(this).display === 'inline') return 0;
        if (isScrollingElement(this) && typeof __native.viewportWidth === 'function') {
          const vw = Number(__native.viewportWidth());
          if (isFinite(vw) && vw > 0) return Math.round(vw);
        }
        const rect = elementContentRectOf(this);
        if (!rect) return 0;
        const pad = elementPaddingPx(this);
        return Math.round(rect.width + pad.left + pad.right);
      },
    },
    clientHeight: {
      configurable: true, enumerable: true,
      get: function () {
        if (getComputedStyleFn(this).display === 'inline') return 0;
        if (isScrollingElement(this) && typeof __native.viewportHeight === 'function') {
          const vh = Number(__native.viewportHeight());
          if (isFinite(vh) && vh > 0) return Math.round(vh);
        }
        const rect = elementContentRectOf(this);
        if (!rect) return 0;
        const pad = elementPaddingPx(this);
        return Math.round(rect.height + pad.top + pad.bottom);
      },
    },
    clientLeft: {
      configurable: true, enumerable: true,
      get: function () { return 0; },
    },
    clientTop: {
      configurable: true, enumerable: true,
      get: function () { return 0; },
    },
    scrollWidth: {
      configurable: true, enumerable: true,
      get: function () {
        const client = this.clientWidth;
        if (isScrollingElement(this)) {
          if (typeof __native.contentSize === 'function') {
            const raw = __native.contentSize();
            if (raw && raw.length >= 2) {
              const width = Number(raw[0]);
              if (isFinite(width)) return Math.max(client, Math.round(width));
            }
          }
          return client;
        }
        if (typeof __native.elementMaxScroll === 'function') {
          const raw = __native.elementMaxScroll(nodeIdOf(this));
          if (raw && raw.length >= 2) {
            const max = Number(raw[0]);
            if (isFinite(max)) return Math.round(client + Math.max(0, max));
          }
        }
        return client;
      },
    },
    scrollHeight: {
      configurable: true, enumerable: true,
      get: function () {
        const client = this.clientHeight;
        if (isScrollingElement(this)) {
          if (typeof __native.contentSize === 'function') {
            const raw = __native.contentSize();
            if (raw && raw.length >= 2) {
              const height = Number(raw[1]);
              if (isFinite(height)) return Math.max(client, Math.round(height));
            }
          }
          return client;
        }
        if (typeof __native.elementMaxScroll === 'function') {
          const raw = __native.elementMaxScroll(nodeIdOf(this));
          if (raw && raw.length >= 2) {
            const max = Number(raw[1]);
            if (isFinite(max)) return Math.round(client + Math.max(0, max));
          }
        }
        return client;
      },
    },
    scrollLeft: {
      configurable: true, enumerable: true,
      get: function () {
        if (isScrollingElement(this)) return Math.round(Number(__native.scrollX()) || 0);
        return elementScrollOffset(this).x;
      },
      set: function (value) {
        const next = Number(value) || 0;
        if (isScrollingElement(this)) {
          __native.scrollTo(next, Number(__native.scrollY()) || 0);
        } else if (typeof __native.elementScrollTo === 'function') {
          const current = elementScrollOffset(this);
          __native.elementScrollTo(nodeIdOf(this), next, current.y);
        } else {
          this.__scrollLeft = next;
        }
      },
    },
    scrollTop: {
      configurable: true, enumerable: true,
      get: function () {
        if (isScrollingElement(this)) return Math.round(Number(__native.scrollY()) || 0);
        return elementScrollOffset(this).y;
      },
      set: function (value) {
        const next = Number(value) || 0;
        if (isScrollingElement(this)) {
          __native.scrollTo(Number(__native.scrollX()) || 0, next);
        } else if (typeof __native.elementScrollTo === 'function') {
          const current = elementScrollOffset(this);
          __native.elementScrollTo(nodeIdOf(this), current.x, next);
        } else {
          this.__scrollTop = next;
        }
      },
    },
    scrollTo: {
      configurable: true, writable: true, enumerable: true,
      value: function (...args) {
        elementScrollCoordinates(this, args, false);
      },
    },
    scrollBy: {
      configurable: true, writable: true, enumerable: true,
      value: function (...args) {
        elementScrollCoordinates(this, args, true);
      },
    },
    scroll: {
      configurable: true, writable: true, enumerable: true,
      value: function (...args) {
        elementScrollCoordinates(this, args, false);
      },
    },
    scrollIntoView: {
      configurable: true, writable: true, enumerable: true,
      value: function (options) {
        const align = scrollIntoViewAlignment(options);
        if (typeof __native.elementScrollIntoView === 'function' &&
            __native.elementScrollIntoView(nodeIdOf(this), align.block, align.inline)) {
          return;
        }
        const rect = this.getBoundingClientRect();
        const vw = Number(windowObj.innerWidth) || 0;
        const vh = Number(windowObj.innerHeight) || 0;
        const block = align.block;
        const inline = align.inline;
        let dy = 0;
        if (block === 'start') dy = rect.top;
        else if (block === 'center') dy = rect.top + rect.height / 2 - vh / 2;
        else if (block === 'end') dy = rect.bottom - vh;
        else if (block === 'nearest') {
          if (rect.top < 0) dy = rect.top;
          else if (rect.bottom > vh) dy = rect.bottom - vh;
        }
        let dx = 0;
        if (inline === 'start') dx = rect.left;
        else if (inline === 'center') dx = rect.left + rect.width / 2 - vw / 2;
        else if (inline === 'end') dx = rect.right - vw;
        else if (inline === 'nearest') {
          if (rect.left < 0) dx = rect.left;
          else if (rect.right > vw) dx = rect.right - vw;
        }
        if (dx !== 0 || dy !== 0) __native.scrollBy(dx, dy);
      },
    },
    outerHTML: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        if (typeof __native.outerHtml === 'function') {
          const html = __native.outerHtml(id);
          return html === undefined || html === null ? '' : String(html);
        }
        return '';
      },
      set: function (value) {
        const parent = this.parentNode;
        if (!parent) {
          throw new DOMException("Failed to set 'outerHTML': This element has no parent node.", 'NoModificationAllowedError');
        }
        const doc = this.ownerDocument || documentObj;
        let context = 'div';
        if (parent.nodeType === 1) context = String(parent.localName || 'div');
        const temp = doc.createElement(context);
        temp.innerHTML = asString(value);
        const nodes = temp.childNodes.slice();
        for (let i = 0; i < nodes.length; i++) parent.insertBefore(nodes[i], this);
        parent.removeChild(this);
      },
    },
    focus: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        if (typeof __native.setActiveElement !== 'function') return;
        const id = nodeIdOf(this);
        const current = Number(__native.activeElement());
        if (current === id) return;
        if (!__native.setActiveElement(id)) return;
        if (current > 0) {
          __native.setActiveElement(-1);
          const previous = wrapNode(current);
          if (previous) {
            dispatchEventObject(previous, new Event('blur', { bubbles: false, cancelable: false, composed: true }), false);
            dispatchEventObject(previous, new Event('focusout', { bubbles: true, cancelable: false, composed: true }), false);
          }
          __native.setActiveElement(id);
        }
        dispatchEventObject(this, new Event('focus', { bubbles: false, cancelable: false, composed: true }), false);
        dispatchEventObject(this, new Event('focusin', { bubbles: true, cancelable: false, composed: true }), false);
      },
    },
    blur: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        if (typeof __native.setActiveElement !== 'function') return;
        const id = nodeIdOf(this);
        const current = Number(__native.activeElement());
        if (current !== id) return;
        if (!__native.setActiveElement(-1)) return;
        dispatchEventObject(this, new Event('blur', { bubbles: false, cancelable: false, composed: true }), false);
        dispatchEventObject(this, new Event('focusout', { bubbles: true, cancelable: false, composed: true }), false);
      },
    },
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

  function charDataOffset(value, length, method) {
    const n = Number(value);
    if (!isFinite(n) || n < 0 || n > length) {
      throw new DOMException(
        "Failed to execute '" + method + "' on 'CharacterData': The offset is out of range.",
        'IndexSizeError'
      );
    }
    return Math.floor(n);
  }

  function charDataCount(value, max) {
    const n = Number(value);
    if (!isFinite(n)) return max;
    if (n <= 0) return 0;
    return Math.min(max, Math.floor(n));
  }

  function CharacterData() {
    throw new TypeError('Illegal constructor');
  }
  CharacterData.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(CharacterData.prototype, 'constructor', {
    value: CharacterData, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(CharacterData.prototype, {
    data: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        return attrOrNull(__native.textContent(id)) || '';
      },
      set: function (value) { setCharacterDataValue(this, value); },
    },
    length: {
      configurable: true, enumerable: true,
      get: function () { return this.data.length; },
    },
    substringData: {
      configurable: true, writable: true, enumerable: true,
      value: function (offset, count) {
        const text = this.data;
        const off = charDataOffset(offset, text.length, 'substringData');
        const c = charDataCount(count, text.length - off);
        return text.slice(off, off + c);
      },
    },
    appendData: {
      configurable: true, writable: true, enumerable: true,
      value: function (data) {
        this.data = this.data + asString(data);
      },
    },
    insertData: {
      configurable: true, writable: true, enumerable: true,
      value: function (offset, data) {
        const text = this.data;
        const off = charDataOffset(offset, text.length, 'insertData');
        this.data = text.slice(0, off) + asString(data) + text.slice(off);
      },
    },
    deleteData: {
      configurable: true, writable: true, enumerable: true,
      value: function (offset, count) {
        const text = this.data;
        const off = charDataOffset(offset, text.length, 'deleteData');
        const c = charDataCount(count, text.length - off);
        this.data = text.slice(0, off) + text.slice(off + c);
      },
    },
    replaceData: {
      configurable: true, writable: true, enumerable: true,
      value: function (offset, count, data) {
        const text = this.data;
        const off = charDataOffset(offset, text.length, 'replaceData');
        const c = charDataCount(count, text.length - off);
        this.data = text.slice(0, off) + asString(data) + text.slice(off + c);
      },
    },
  });

  function Text(data) {
    if (!(this instanceof Text)) {
      throw new TypeError("Failed to construct 'Text': Please use the 'new' operator.");
    }
    return documentObj.createTextNode(data === undefined || data === null ? '' : String(data));
  }
  Text.prototype = Object.create(CharacterData.prototype);
  Object.defineProperty(Text.prototype, 'constructor', {
    value: Text, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperty(Text.prototype, 'assignedSlot', {
    configurable: true, enumerable: true,
    get: function () {
      const id = nodeIdOf(this);
      const slot = assignedSlotId(id);
      return slot >= 0 ? wrapNode(slot) : null;
    },
  });
  Object.defineProperties(Text.prototype, {
    wholeText: {
      configurable: true, enumerable: true,
      get: function () {
        let text = this.data;
        let prev = this.previousSibling;
        let guard = 0;
        while (prev && (prev.nodeType === 3 || prev.nodeType === 4) && guard++ < 200000) {
          text = prev.data + text;
          prev = prev.previousSibling;
        }
        let next = this.nextSibling;
        guard = 0;
        while (next && (next.nodeType === 3 || next.nodeType === 4) && guard++ < 200000) {
          text += next.data;
          next = next.nextSibling;
        }
        return text;
      },
    },
    splitText: {
      configurable: true, writable: true, enumerable: true,
      value: function (offset) {
        const text = this.data;
        const off = charDataOffset(offset, text.length, 'splitText');
        const tail = text.slice(off);
        this.data = text.slice(0, off);
        const doc = this.ownerDocument || documentObj;
        const newNode = doc.createTextNode(tail);
        const parent = this.parentNode;
        if (parent) parent.insertBefore(newNode, this.nextSibling);
        return newNode;
      },
    },
  });

  function Comment(data) {
    if (!(this instanceof Comment)) {
      throw new TypeError("Failed to construct 'Comment': Please use the 'new' operator.");
    }
    return documentObj.createComment(data === undefined || data === null ? '' : String(data));
  }
  Comment.prototype = Object.create(CharacterData.prototype);
  Object.defineProperty(Comment.prototype, 'constructor', {
    value: Comment, writable: true, enumerable: false, configurable: true,
  });

  function CDATASection() {
    throw new TypeError('Illegal constructor');
  }
  CDATASection.prototype = Object.create(Text.prototype);
  Object.defineProperty(CDATASection.prototype, 'constructor', {
    value: CDATASection, writable: true, enumerable: false, configurable: true,
  });

  function ProcessingInstruction() {
    throw new TypeError('Illegal constructor');
  }
  ProcessingInstruction.prototype = Object.create(CharacterData.prototype);
  Object.defineProperty(ProcessingInstruction.prototype, 'constructor', {
    value: ProcessingInstruction, writable: true, enumerable: false, configurable: true,
  });

  function DocumentType() {
    throw new TypeError('Illegal constructor');
  }
  DocumentType.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(DocumentType.prototype, 'constructor', {
    value: DocumentType, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(DocumentType.prototype, {
    name: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        if (typeof __native.doctypeName === 'function') {
          const value = __native.doctypeName(id);
          if (value !== undefined && value !== null) return String(value);
        }
        return '';
      },
    },
    publicId: {
      configurable: true, enumerable: true,
      get: function () { return ''; },
    },
    systemId: {
      configurable: true, enumerable: true,
      get: function () { return ''; },
    },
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
        setAttributeById(id, attrName, asString(value));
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
        if (value) setAttributeById(id, attrName, '');
        else removeAttributeById(id, attrName);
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
        setAttributeById(id, attrName, isFinite(n) ? String(n) : '0');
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
        setAttributeById(id, attrName, asString(value));
      },
    });
  }

  function reflectedAttrName(prop) {
    switch (prop) {
      case 'htmlFor': return 'for';
      case 'inputMode': return 'inputmode';
      case 'enterKeyHint': return 'enterkeyhint';
      case 'referrerPolicy': return 'referrerpolicy';
      case 'crossOrigin': return 'crossorigin';
      case 'readOnly': return 'readonly';
      case 'noValidate': return 'novalidate';
      case 'formNoValidate': return 'formnovalidate';
      case 'itemScope': return 'itemscope';
      case 'noModule': return 'nomodule';
      case 'maxLength': return 'maxlength';
      case 'minLength': return 'minlength';
      case 'colSpan': return 'colspan';
      case 'rowSpan': return 'rowspan';
      case 'tabIndex': return 'tabindex';
      default: return prop.toLowerCase();
    }
  }
  function defineReflected(proto, kind, props) {
    for (let i = 0; i < props.length; i++) {
      const prop = props[i];
      if (Object.prototype.hasOwnProperty.call(proto, prop)) continue;
      const attr = reflectedAttrName(prop);
      if (kind === 'string') reflectString(proto, prop, attr);
      else if (kind === 'url') reflectUrl(proto, prop, attr);
      else if (kind === 'bool') reflectBool(proto, prop, attr);
      else if (kind === 'number') reflectNumber(proto, prop, attr);
    }
  }

  // Only truly global HTML attributes belong on HTMLElement.prototype.
  // Element-specific reflections live on their Web IDL interfaces so a
  // Polymer/custom-element property named e.g. `async` or `as` is not
  // hijacked by an inherited attribute setter (which caused either
  // "Illegal invocation" or attributeChangedCallback recursion).
  defineReflected(HTMLElement.prototype, 'string', ['title', 'lang', 'dir', 'role', 'slot']);
  defineReflected(HTMLElement.prototype, 'bool', ['hidden', 'autofocus', 'itemScope']);
  defineReflected(HTMLElement.prototype, 'number', ['tabIndex']);

  defineReflected(HTMLAnchorElement.prototype, 'url', ['href']);
  defineReflected(HTMLAnchorElement.prototype, 'string', ['rel', 'target', 'download', 'type', 'referrerPolicy']);
  defineReflected(HTMLAreaElement.prototype, 'url', ['href']);
  defineReflected(HTMLAreaElement.prototype, 'string', ['alt', 'rel', 'target', 'download', 'type', 'referrerPolicy']);
  defineReflected(HTMLBaseElement.prototype, 'url', ['href']);
  defineReflected(HTMLBaseElement.prototype, 'string', ['target']);
  defineReflected(HTMLLinkElement.prototype, 'url', ['href']);
  defineReflected(HTMLLinkElement.prototype, 'string', ['rel', 'type', 'media', 'as', 'sizes', 'integrity', 'charset', 'crossOrigin', 'referrerPolicy']);
  defineReflected(HTMLLinkElement.prototype, 'bool', ['disabled']);
  defineReflected(HTMLMetaElement.prototype, 'string', ['name', 'content', 'charset', 'media']);
  defineReflected(HTMLScriptElement.prototype, 'url', ['src']);
  defineReflected(HTMLScriptElement.prototype, 'string', ['type', 'charset', 'integrity', 'crossOrigin', 'referrerPolicy', 'event', 'htmlFor']);
  defineReflected(HTMLScriptElement.prototype, 'bool', ['async', 'defer', 'noModule']);
  defineReflected(HTMLImageElement.prototype, 'url', ['src']);
  defineReflected(HTMLImageElement.prototype, 'string', ['alt', 'srcset', 'sizes', 'loading', 'decoding', 'crossOrigin', 'referrerPolicy']);

  function imageDimensionsOf(el) {
    const id = nodeIdOf(el);
    if (id === undefined || id === null || typeof __native.imageDimensions !== 'function') return [0, 0];
    const raw = __native.imageDimensions(id);
    return raw && raw.length >= 2 ? raw : [0, 0];
  }
  Object.defineProperties(HTMLImageElement.prototype, {
    width: {
      configurable: true, enumerable: true,
      get() {
        const id = nodeIdOf(this);
        const raw = __native.getAttribute(id, 'width');
        if (raw !== null && raw !== undefined && String(raw).trim() !== '') {
          const n = Number(raw);
          return isFinite(n) ? n : 0;
        }
        return imageDimensionsOf(this)[0];
      },
      set(value) {
        const n = Number(value);
        setAttributeById(nodeIdOf(this), 'width', isFinite(n) ? String(n) : '0');
      },
    },
    height: {
      configurable: true, enumerable: true,
      get() {
        const id = nodeIdOf(this);
        const raw = __native.getAttribute(id, 'height');
        if (raw !== null && raw !== undefined && String(raw).trim() !== '') {
          const n = Number(raw);
          return isFinite(n) ? n : 0;
        }
        return imageDimensionsOf(this)[1];
      },
      set(value) {
        const n = Number(value);
        setAttributeById(nodeIdOf(this), 'height', isFinite(n) ? String(n) : '0');
      },
    },
    naturalWidth: {
      configurable: true, enumerable: true,
      get() { return imageDimensionsOf(this)[0]; },
    },
    naturalHeight: {
      configurable: true, enumerable: true,
      get() { return imageDimensionsOf(this)[1]; },
    },
    complete: {
      configurable: true, enumerable: true,
      get() {
        const id = nodeIdOf(this);
        if (typeof __native.imageComplete !== 'function') return true;
        return !!__native.imageComplete(id);
      },
    },
    currentSrc: {
      configurable: true, enumerable: true,
      get() {
        const id = nodeIdOf(this);
        if (typeof __native.imageCurrentSrc !== 'function') return '';
        const src = __native.imageCurrentSrc(id);
        return src === null || src === undefined ? '' : String(src);
      },
    },
    decode: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const img = this;
        return new Promise(function (resolve, reject) {
          const fail = function () {
            reject(new DOMException('The image could not be decoded.', 'EncodingError'));
          };
          const finish = function () {
            if (img.naturalWidth > 0 || img.naturalHeight > 0) resolve();
            else fail();
          };
          if (img.complete) { finish(); return; }
          const cleanup = function () {
            img.removeEventListener('load', onLoad);
            img.removeEventListener('error', onError);
          };
          const onLoad = function () { cleanup(); resolve(); };
          const onError = function () { cleanup(); fail(); };
          img.addEventListener('load', onLoad, { once: true });
          img.addEventListener('error', onError, { once: true });
          if (img.complete) { cleanup(); finish(); }
        });
      },
    },
  });
  defineReflected(HTMLIFrameElement.prototype, 'url', ['src']);
  defineReflected(HTMLIFrameElement.prototype, 'string', ['name', 'loading', 'referrerPolicy']);
  defineReflected(HTMLIFrameElement.prototype, 'number', ['width', 'height']);
  defineReflected(HTMLEmbedElement.prototype, 'url', ['src']);
  defineReflected(HTMLEmbedElement.prototype, 'string', ['type']);
  defineReflected(HTMLEmbedElement.prototype, 'number', ['width', 'height']);
  defineReflected(HTMLObjectElement.prototype, 'string', ['type', 'name']);
  defineReflected(HTMLObjectElement.prototype, 'number', ['width', 'height']);
  defineReflected(HTMLMediaElement.prototype, 'url', ['src', 'poster']);
  defineReflected(HTMLMediaElement.prototype, 'string', ['preload', 'crossOrigin']);
  defineReflected(HTMLMediaElement.prototype, 'bool', ['controls', 'autoplay', 'loop', 'muted']);
  defineReflected(HTMLSourceElement.prototype, 'url', ['src']);
  defineReflected(HTMLSourceElement.prototype, 'string', ['type', 'media', 'srcset', 'sizes']);
  defineReflected(HTMLTrackElement.prototype, 'url', ['src']);
  defineReflected(HTMLTrackElement.prototype, 'string', ['kind', 'srclang', 'label']);
  defineReflected(HTMLTrackElement.prototype, 'bool', ['default']);
  defineReflected(HTMLInputElement.prototype, 'string', ['name', 'placeholder', 'accept', 'autocomplete', 'pattern', 'min', 'max', 'step', 'inputMode', 'enterKeyHint', 'type']);
  defineReflected(HTMLInputElement.prototype, 'bool', ['disabled', 'readOnly', 'required', 'multiple']);
  defineReflected(HTMLInputElement.prototype, 'number', ['width', 'height', 'size', 'maxLength', 'minLength']);
  defineReflected(HTMLButtonElement.prototype, 'string', ['type', 'name']);
  defineReflected(HTMLButtonElement.prototype, 'bool', ['disabled', 'formNoValidate']);
  defineReflected(HTMLSelectElement.prototype, 'string', ['name', 'autocomplete']);
  defineReflected(HTMLSelectElement.prototype, 'bool', ['disabled', 'multiple', 'required']);
  defineReflected(HTMLSelectElement.prototype, 'number', ['size']);
  defineReflected(HTMLTextAreaElement.prototype, 'string', ['name', 'placeholder', 'autocomplete', 'wrap']);
  defineReflected(HTMLTextAreaElement.prototype, 'bool', ['disabled', 'readOnly', 'required']);
  defineReflected(HTMLTextAreaElement.prototype, 'number', ['rows', 'cols', 'maxLength', 'minLength']);
  defineReflected(HTMLFormElement.prototype, 'url', ['action']);
  defineReflected(HTMLFormElement.prototype, 'string', ['name', 'target', 'enctype', 'autocomplete', 'method']);
  defineReflected(HTMLFormElement.prototype, 'bool', ['noValidate']);
  defineReflected(HTMLOptionElement.prototype, 'bool', ['disabled', 'selected']);
  defineReflected(HTMLDetailsElement.prototype, 'bool', ['open']);
  defineReflected(HTMLDialogElement.prototype, 'bool', ['open']);
  defineReflected(HTMLFieldSetElement.prototype, 'bool', ['disabled']);
  defineReflected(HTMLFieldSetElement.prototype, 'string', ['name']);
  defineReflected(HTMLTableCellElement.prototype, 'number', ['colSpan', 'rowSpan']);
  defineReflected(HTMLOListElement.prototype, 'number', ['start']);
  defineReflected(HTMLLabelElement.prototype, 'string', ['htmlFor']);
  defineReflected(HTMLOutputElement.prototype, 'string', ['htmlFor', 'name']);
  defineReflected(HTMLSlotElement.prototype, 'string', ['name']);
  defineReflected(HTMLMapElement.prototype, 'string', ['name']);
  defineReflected(HTMLStyleElement.prototype, 'string', ['media', 'type']);

  // Element namespace attributes and hasAttributes (own on Element.prototype
  // so ShadyDOM's native method capture sees them).
  Object.defineProperties(Element.prototype, {
    hasAttributes: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const id = nodeIdOf(this);
        return __native.getAttributeNames(id).length > 0;
      },
    },
    setAttributeNS: {
      configurable: true, writable: true, enumerable: true,
      value: function (namespace, qualifiedName, value) {
        if (qualifiedName === undefined || qualifiedName === null) {
          throw new TypeError("Failed to execute 'setAttributeNS' on 'Element': 2 arguments required.");
        }
        const q = String(qualifiedName);
        const key = q.indexOf(':') >= 0 ? q : namespaceLocalName(q);
        setAttributeById(nodeIdOf(this), key, String(value));
      },
    },
    getAttributeNS: {
      configurable: true, writable: true, enumerable: true,
      value: function (namespace, localName) {
        if (localName === undefined || localName === null) return null;
        const id = nodeIdOf(this);
        const names = namespaceCandidateNames(namespace, localName);
        for (let i = 0; i < names.length; i++) {
          const value = attrOrNull(__native.getAttribute(id, names[i]));
          if (value !== null) return value;
        }
        return null;
      },
    },
    removeAttributeNS: {
      configurable: true, writable: true, enumerable: true,
      value: function (namespace, localName) {
        if (localName === undefined || localName === null) return;
        const id = nodeIdOf(this);
        const names = namespaceCandidateNames(namespace, localName);
        for (let i = 0; i < names.length; i++) {
          if (attrOrNull(__native.getAttribute(id, names[i])) !== null) {
            removeAttributeById(id, names[i]);
            return;
          }
        }
      },
    },
    hasAttributeNS: {
      configurable: true, writable: true, enumerable: true,
      value: function (namespace, localName) {
        if (localName === undefined || localName === null) return false;
        const id = nodeIdOf(this);
        const names = namespaceCandidateNames(namespace, localName);
        for (let i = 0; i < names.length; i++) {
          if (attrOrNull(__native.getAttribute(id, names[i])) !== null) return true;
        }
        return false;
      },
    },
    getAttributeNodeNS: {
      configurable: true, writable: true, enumerable: true,
      value: function (namespace, localName) {
        if (localName === undefined || localName === null) return null;
        const id = nodeIdOf(this);
        const names = namespaceCandidateNames(namespace, localName);
        for (let i = 0; i < names.length; i++) {
          const value = attrOrNull(__native.getAttribute(id, names[i]));
          if (value !== null) return makeAttrObject(id, names[i], value);
        }
        return null;
      },
    },
    setAttributeNodeNS: {
      configurable: true, writable: true, enumerable: true,
      value: function (attr) {
        if (!attr || typeof attr.name !== 'string') {
          throw new TypeError("Failed to execute 'setAttributeNodeNS' on 'Element': parameter 1 is not of type 'Attr'.");
        }
        setAttributeById(nodeIdOf(this), attr.name, attr.value === undefined ? '' : String(attr.value));
        return null;
      },
    },
  });

  // -------------------------------------------------------------------
  // HTML media elements (Phase 1: real platform playback via native bridge;
  // MediaSource/SourceBuffer/MSE remain intentionally undefined).
  // -------------------------------------------------------------------
  function MediaError(code, message) {
    this.code = code;
    this.message = message === undefined ? '' : String(message);
  }
  MediaError.prototype = Object.create(Object.prototype);
  Object.defineProperty(MediaError.prototype, 'constructor', {
    value: MediaError, writable: true, enumerable: false, configurable: true,
  });
  MediaError.MEDIA_ERR_ABORTED = 1;
  MediaError.MEDIA_ERR_NETWORK = 2;
  MediaError.MEDIA_ERR_DECODE = 3;
  MediaError.MEDIA_ERR_SRC_NOT_SUPPORTED = 4;

  function mediaRawProp(el, name) {
    const id = nodeIdOf(el);
    if (id === undefined || id === null || typeof __native.mediaProperty !== 'function') return null;
    const raw = __native.mediaProperty(id, name);
    return raw === null || raw === undefined ? null : String(raw);
  }
  function mediaNumber(el, name, fallback) {
    const raw = mediaRawProp(el, name);
    if (raw === null) return fallback;
    const n = Number(raw);
    return isFinite(n) ? n : fallback;
  }
  function mediaBool(el, name, fallback) {
    const raw = mediaRawProp(el, name);
    if (raw === null) return fallback;
    return raw === 'true' || raw === '1';
  }
  function mediaTimeRanges(startValue, endValue, hasRange) {
    return {
      length: hasRange ? 1 : 0,
      start: function (index) {
        if (!hasRange || index !== 0) throw new DOMException('Index out of range', 'IndexSizeError');
        return startValue;
      },
      end: function (index) {
        if (!hasRange || index !== 0) throw new DOMException('Index out of range', 'IndexSizeError');
        return endValue;
      },
    };
  }

  function mediaSettlePlayWaiters(el, kind, error) {
    const waiters = el.__mediaPlayWaiters || [];
    el.__mediaPlayWaiters = [];
    for (let i = 0; i < waiters.length; i++) {
      if (kind === 'resolve') waiters[i].resolve();
      else waiters[i].reject(error);
    }
  }

  Object.defineProperties(HTMLMediaElement, {
    NETWORK_EMPTY: { value: 0, enumerable: true },
    NETWORK_IDLE: { value: 1, enumerable: true },
    NETWORK_LOADING: { value: 2, enumerable: true },
    NETWORK_NO_SOURCE: { value: 3, enumerable: true },
    HAVE_NOTHING: { value: 0, enumerable: true },
    HAVE_METADATA: { value: 1, enumerable: true },
    HAVE_CURRENT_DATA: { value: 2, enumerable: true },
    HAVE_FUTURE_DATA: { value: 3, enumerable: true },
    HAVE_ENOUGH_DATA: { value: 4, enumerable: true },
  });
  Object.defineProperties(HTMLMediaElement.prototype, {
    NETWORK_EMPTY: { value: 0, enumerable: true },
    NETWORK_IDLE: { value: 1, enumerable: true },
    NETWORK_LOADING: { value: 2, enumerable: true },
    NETWORK_NO_SOURCE: { value: 3, enumerable: true },
    HAVE_NOTHING: { value: 0, enumerable: true },
    HAVE_METADATA: { value: 1, enumerable: true },
    HAVE_CURRENT_DATA: { value: 2, enumerable: true },
    HAVE_FUTURE_DATA: { value: 3, enumerable: true },
    HAVE_ENOUGH_DATA: { value: 4, enumerable: true },
    currentSrc: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'currentSrc');
        if (raw !== null) return raw;
        const src = this.getAttribute('src');
        if (!src) return '';
        try { return new URL(src, documentObj.baseURI || documentObj.URL).href; } catch (_e) { return String(src); }
      },
    },
    volume: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'volume');
        if (raw !== null) {
          const n = Number(raw);
          if (isFinite(n)) return n;
        }
        return this.__volume === undefined ? 1 : this.__volume;
      },
      set: function (v) {
        const n = Number(v);
        if (!isFinite(n)) throw new TypeError("Failed to set the 'volume' property on 'HTMLMediaElement': The provided double value is non-finite.");
        const clamped = Math.max(0, Math.min(1, n));
        this.__volume = clamped;
        const id = nodeIdOf(this);
        if (typeof __native.mediaSetVolume === 'function') __native.mediaSetVolume(id, clamped);
      },
    },
    playbackRate: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'playbackRate');
        if (raw !== null) {
          const n = Number(raw);
          if (isFinite(n)) return n;
        }
        return this.__playbackRate === undefined ? 1 : this.__playbackRate;
      },
      set: function (v) {
        const n = Number(v);
        if (isFinite(n) && n > 0) {
          this.__playbackRate = n;
          const id = nodeIdOf(this);
          if (typeof __native.mediaSetRate === 'function') __native.mediaSetRate(id, n);
        }
      },
    },
    defaultPlaybackRate: {
      configurable: true, enumerable: true,
      get: function () { return this.__defaultPlaybackRate === undefined ? 1 : this.__defaultPlaybackRate; },
      set: function (v) {
        const n = Number(v);
        if (isFinite(n) && n > 0) this.__defaultPlaybackRate = n;
      },
    },
    currentTime: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'currentTime');
        if (raw === null) return 0;
        const n = Number(raw);
        return isFinite(n) ? n : 0;
      },
      set: function (v) {
        const n = Number(v);
        if (!isFinite(n)) throw new TypeError("Failed to set the 'currentTime' property on 'HTMLMediaElement': The provided double value is non-finite.");
        const id = nodeIdOf(this);
        if (typeof __native.mediaSetCurrentTime === 'function') __native.mediaSetCurrentTime(id, n);
      },
    },
    duration: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'duration');
        return raw === null ? NaN : Number(raw);
      },
    },
    paused: {
      configurable: true, enumerable: true,
      get: function () { return mediaBool(this, 'paused', true); },
    },
    ended: {
      configurable: true, enumerable: true,
      get: function () { return mediaBool(this, 'ended', false); },
    },
    seeking: {
      configurable: true, enumerable: true,
      get: function () { return mediaBool(this, 'seeking', false); },
    },
    readyState: {
      configurable: true, enumerable: true,
      get: function () { return mediaNumber(this, 'readyState', 0); },
    },
    networkState: {
      configurable: true, enumerable: true,
      get: function () { return mediaNumber(this, 'networkState', 0); },
    },
    buffered: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'buffered');
        if (raw !== null) return mseTimeRangesFromString(raw);
        const duration = this.duration;
        const ready = this.readyState >= 4;
        const end = ready && isFinite(duration) && duration > 0 ? duration : 0;
        return mediaTimeRanges(0, end, end > 0);
      },
    },
    played: {
      configurable: true, enumerable: true,
      get: function () {
        const t = this.currentTime;
        return mediaTimeRanges(0, t, t > 0);
      },
    },
    seekable: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = mediaRawProp(this, 'buffered');
        if (raw !== null) return mseTimeRangesFromString(raw);
        const duration = this.duration;
        const end = isFinite(duration) && duration > 0 ? duration : 0;
        return mediaTimeRanges(0, end, end > 0);
      },
    },
    getVideoPlaybackQuality: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        return {
          creationTime: typeof performance !== 'undefined' && performance.now ? performance.now() : 0,
          totalVideoFrames: 0,
          droppedVideoFrames: 0,
          corruptedVideoFrames: 0,
          totalFrameDelay: 0,
        };
      },
    },
    error: {
      configurable: true, enumerable: true,
      get: function () {
        const code = mediaNumber(this, 'errorCode', 0);
        if (!code) return null;
        const raw = mediaRawProp(this, 'errorMessage');
        return new MediaError(code, raw === null ? '' : raw);
      },
    },
    canPlayType: {
      configurable: true, writable: true, enumerable: true,
      value: function (type) {
        const mediaType = type === undefined || type === null ? '' : String(type);
        if (typeof __native.mediaCanPlayType !== 'function') return '';
        const result = String(__native.mediaCanPlayType(mediaType));
        return result === 'probably' || result === 'maybe' ? result : '';
      },
    },
    load: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const id = nodeIdOf(this);
        if (typeof __native.mediaLoad === 'function') __native.mediaLoad(id);
      },
    },
    play: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const self = this;
        const id = nodeIdOf(this);
        let status = 'not_supported';
        if (typeof __native.mediaPlay === 'function') status = String(__native.mediaPlay(id));
        if (status !== 'ok') {
          const message = status === 'no_source'
            ? 'The element has no supported sources.'
            : 'Media playback is not supported';
          return Promise.reject(new DOMException(message, 'NotSupportedError'));
        }
        return new Promise(function (resolve, reject) {
          if (!self.__mediaPlayWaiters) self.__mediaPlayWaiters = [];
          self.__mediaPlayWaiters.push({ resolve: resolve, reject: reject });
          if (self.__mediaPlayListenersBound) return;
          self.__mediaPlayListenersBound = true;
          self.addEventListener('playing', function () { mediaSettlePlayWaiters(self, 'resolve'); });
          self.addEventListener('error', function () {
            const err = self.error;
            const msg = err && err.message ? err.message : 'The media could not be played.';
            mediaSettlePlayWaiters(self, 'reject', new DOMException(msg, 'NotSupportedError'));
          });
        });
      },
    },
    pause: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        const id = nodeIdOf(this);
        if (typeof __native.mediaPause === 'function') __native.mediaPause(id);
        mediaSettlePlayWaiters(this, 'reject', new DOMException('The play() request was interrupted by a call to pause().', 'AbortError'));
      },
    },
    fastSeek: {
      configurable: true, writable: true, enumerable: true,
      value: function (time) {
        const n = Number(time);
        if (!isFinite(n)) return;
        const id = nodeIdOf(this);
        if (typeof __native.mediaSetCurrentTime === 'function') __native.mediaSetCurrentTime(id, n);
      },
    },
    addTextTrack: {
      configurable: true, writable: true, enumerable: true,
      value: function (kind, label, language) {
        return {
          kind: kind === undefined ? 'subtitles' : String(kind),
          label: label === undefined ? '' : String(label),
          language: language === undefined ? '' : String(language),
          mode: 'disabled',
          cues: [],
          activeCues: null,
          addCue: function () {},
          removeCue: function () {},
        };
      },
    },
  });
  Object.defineProperties(HTMLVideoElement.prototype, {
    videoWidth: {
      configurable: true, enumerable: true,
      get: function () { return mediaNumber(this, 'videoWidth', 0); },
    },
    videoHeight: {
      configurable: true, enumerable: true,
      get: function () { return mediaNumber(this, 'videoHeight', 0); },
    },
  });

  // -------------------------------------------------------------------
  // Media Source Extensions (MSE): H.264/AAC fragmented MP4 only.
  // MediaSource/SourceBuffer are exposed only when the host backend reports
  // MSE support; isTypeSupported() uses the host's real codec validation.
  // -------------------------------------------------------------------
  const mseSources = new Map();
  const mseSourceBuffers = new Map();

  function mseThrowStatus(status) {
    let code = String(status || '');
    if (code.indexOf('err:') === 0) code = code.slice(4);
    if (code === 'type') {
      throw new TypeError('Failed to execute media operation: invalid argument');
    }
    const names = {
      invalid_state: 'InvalidStateError',
      not_supported: 'NotSupportedError',
      quota: 'QuotaExceededError',
      not_found: 'NotFoundError',
    };
    throw new DOMException('MediaSource operation failed: ' + code, names[code] || 'InvalidStateError');
  }
  function mseCheck(status) {
    if (String(status) === 'ok') return;
    mseThrowStatus(status);
  }
  function mseTimeRanges(flat) {
    const pairs = [];
    for (let i = 0; i + 1 < flat.length; i += 2) {
      pairs.push([Number(flat[i]), Number(flat[i + 1])]);
    }
    return {
      length: pairs.length,
      start: function (index) {
        if (index < 0 || index >= pairs.length) throw new DOMException('Index out of range', 'IndexSizeError');
        return pairs[index][0];
      },
      end: function (index) {
        if (index < 0 || index >= pairs.length) throw new DOMException('Index out of range', 'IndexSizeError');
        return pairs[index][1];
      },
    };
  }
  function mseTimeRangesFromString(raw) {
    const flat = [];
    if (raw) {
      const parts = String(raw).split(';');
      for (let i = 0; i < parts.length; i++) {
        if (!parts[i]) continue;
        const pair = parts[i].split(',');
        if (pair.length === 2) flat.push(Number(pair[0]), Number(pair[1]));
      }
    }
    return mseTimeRanges(flat);
  }

  function MediaSource() {
    if (!(this instanceof MediaSource)) {
      throw new TypeError("Failed to construct 'MediaSource': Please use the 'new' operator.");
    }
    const id = typeof __native.mseCreate === 'function' ? Number(__native.mseCreate()) : 0;
    if (!(id > 0)) {
      throw new DOMException('MediaSource is not supported by this host', 'NotSupportedError');
    }
    defineHidden(this, '_id', id, true);
    defineHidden(this, '_sourceBuffers', [], true);
    defineHidden(this, '_objectUrls', [], true);
    mseSources.set(id, this);
  }
  MediaSource.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(MediaSource.prototype, 'constructor', {
    value: MediaSource, writable: true, enumerable: false, configurable: true,
  });
  MediaSource.isTypeSupported = function (type) {
    const mediaType = type === undefined || type === null ? '' : String(type);
    if (typeof __native.mseIsTypeSupported !== 'function') return false;
    return !!__native.mseIsTypeSupported(mediaType);
  };
  Object.defineProperties(MediaSource.prototype, {
    sourceBuffers: {
      configurable: true, enumerable: true,
      get: function () { return this._sourceBuffers; },
    },
    activeSourceBuffers: {
      configurable: true, enumerable: true,
      get: function () { return this._sourceBuffers; },
    },
    readyState: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSourceProperty === 'function'
          ? __native.mseSourceProperty(this._id, 'readyState') : null;
        return raw === null || raw === undefined ? 'closed' : String(raw);
      },
    },
    duration: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSourceProperty === 'function'
          ? __native.mseSourceProperty(this._id, 'duration') : null;
        if (raw === null || raw === undefined) return NaN;
        const n = Number(raw);
        return isFinite(n) || n === Infinity ? n : NaN;
      },
      set: function (value) {
        const n = Number(value);
        if (Number.isNaN(n) || n < 0) {
          throw new TypeError("Failed to set the 'duration' property on 'MediaSource': invalid duration.");
        }
        if (typeof __native.mseSetDuration !== 'function') {
          throw new DOMException('MediaSource is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSetDuration(this._id, n));
      },
    },
    addSourceBuffer: {
      configurable: true, writable: true, enumerable: true,
      value: function (type) {
        const mediaType = String(type);
        if (typeof __native.mseAddSourceBuffer !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'NotSupportedError');
        }
        const result = String(__native.mseAddSourceBuffer(this._id, mediaType));
        if (result.indexOf('ok:') !== 0) mseThrowStatus(result);
        const sbId = Number(result.slice(3));
        const sb = Object.create(SourceBuffer.prototype);
        defineHidden(sb, '_id', sbId, true);
        defineHidden(sb, '_source', this, true);
        defineHidden(sb, '_type', mediaType, true);
        defineHidden(sb, '_removed', false, true);
        this._sourceBuffers.push(sb);
        mseSourceBuffers.set(sbId, sb);
        return sb;
      },
    },
    removeSourceBuffer: {
      configurable: true, writable: true, enumerable: true,
      value: function (sb) {
        if (!(sb instanceof SourceBuffer)) {
          throw new TypeError("Failed to execute 'removeSourceBuffer' on 'MediaSource': parameter 1 is not of type 'SourceBuffer'.");
        }
        const idx = this._sourceBuffers.indexOf(sb);
        if (idx < 0) throw new DOMException('SourceBuffer is not in sourceBuffers', 'NotFoundError');
        this._sourceBuffers.splice(idx, 1);
        sb._removed = true;
        mseSourceBuffers.delete(sb._id);
        if (typeof __native.mseRemoveSourceBuffer === 'function') {
          __native.mseRemoveSourceBuffer(this._id, sb._id);
        }
      },
    },
    endOfStream: {
      configurable: true, writable: true, enumerable: true,
      value: function (error) {
        let err = null;
        if (error !== undefined && error !== null) {
          const text = String(error);
          if (text !== 'network' && text !== 'decode') {
            throw new TypeError("Failed to execute 'endOfStream' on 'MediaSource': invalid error argument.");
          }
          err = text;
        }
        if (typeof __native.mseEndOfStream !== 'function') {
          throw new DOMException('MediaSource is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseEndOfStream(this._id, err));
      },
    },
  });

  function SourceBuffer() {
    throw new TypeError('Illegal constructor');
  }
  SourceBuffer.prototype = Object.create(EventTarget.prototype);
  Object.defineProperty(SourceBuffer.prototype, 'constructor', {
    value: SourceBuffer, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(SourceBuffer.prototype, {
    updating: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSbProperty === 'function'
          ? __native.mseSbProperty(this._id, 'updating') : null;
        return raw === 'true' || raw === '1';
      },
    },
    mode: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSbProperty === 'function'
          ? __native.mseSbProperty(this._id, 'mode') : null;
        return raw === null || raw === undefined ? 'segments' : String(raw);
      },
      set: function (value) {
        const mode = String(value);
        if (mode !== 'segments' && mode !== 'sequence') {
          throw new TypeError("Failed to set the 'mode' property on 'SourceBuffer': invalid mode.");
        }
        if (typeof __native.mseSbSetMode !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbSetMode(this._id, mode));
      },
    },
    timestampOffset: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSbProperty === 'function'
          ? __native.mseSbProperty(this._id, 'timestampOffset') : null;
        const n = Number(raw);
        return isFinite(n) ? n : 0;
      },
      set: function (value) {
        const n = Number(value);
        if (!isFinite(n)) {
          throw new TypeError("Failed to set the 'timestampOffset' property on 'SourceBuffer': invalid offset.");
        }
        if (typeof __native.mseSbSetTimestampOffset !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbSetTimestampOffset(this._id, n));
      },
    },
    appendWindowStart: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSbProperty === 'function'
          ? __native.mseSbProperty(this._id, 'appendWindowStart') : null;
        const n = Number(raw);
        return isFinite(n) && n >= 0 ? n : 0;
      },
      set: function (value) {
        const start = Number(value);
        if (!isFinite(start) || start < 0) {
          throw new TypeError("Failed to set the 'appendWindowStart' property on 'SourceBuffer': invalid time.");
        }
        const currentEnd = this.appendWindowEnd;
        if (typeof __native.mseSbSetAppendWindow !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbSetAppendWindow(this._id, start, currentEnd));
      },
    },
    appendWindowEnd: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSbProperty === 'function'
          ? __native.mseSbProperty(this._id, 'appendWindowEnd') : null;
        const n = Number(raw);
        return Number.isNaN(n) ? Infinity : n;
      },
      set: function (value) {
        const end = Number(value);
        if (Number.isNaN(end)) {
          throw new TypeError("Failed to set the 'appendWindowEnd' property on 'SourceBuffer': invalid time.");
        }
        const currentStart = this.appendWindowStart;
        if (typeof __native.mseSbSetAppendWindow !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbSetAppendWindow(this._id, currentStart, end));
      },
    },
    buffered: {
      configurable: true, enumerable: true,
      get: function () {
        const flat = typeof __native.mseSbBuffered === 'function'
          ? __native.mseSbBuffered(this._id) : [];
        return mseTimeRanges(flat || []);
      },
    },
    type: {
      configurable: true, enumerable: true,
      get: function () {
        const raw = typeof __native.mseSbProperty === 'function'
          ? __native.mseSbProperty(this._id, 'type') : null;
        return raw === null || raw === undefined ? this._type : String(raw);
      },
    },
    appendBuffer: {
      configurable: true, writable: true, enumerable: true,
      value: function (data) {
        if (this._removed) throw new DOMException('SourceBuffer has been removed', 'InvalidStateError');
        let view;
        if (data instanceof ArrayBuffer) {
          view = new Uint8Array(data);
        } else if (ArrayBuffer.isView(data)) {
          view = new Uint8Array(data.buffer, data.byteOffset, data.byteLength);
        } else {
          throw new TypeError("Failed to execute 'appendBuffer' on 'SourceBuffer': parameter 1 is not of type 'BufferSource'.");
        }
        if (typeof __native.mseSbAppend !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbAppend(this._id, view));
      },
    },
    abort: {
      configurable: true, writable: true, enumerable: true,
      value: function () {
        if (this._removed) throw new DOMException('SourceBuffer has been removed', 'InvalidStateError');
        if (typeof __native.mseSbAbort !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbAbort(this._id));
      },
    },
    remove: {
      configurable: true, writable: true, enumerable: true,
      value: function (start, end) {
        if (this._removed) throw new DOMException('SourceBuffer has been removed', 'InvalidStateError');
        const s = Number(start);
        const e = Number(end);
        if (!isFinite(s) || s < 0 || Number.isNaN(e) || e <= s) {
          throw new TypeError("Failed to execute 'remove' on 'SourceBuffer': invalid time range.");
        }
        if (typeof __native.mseSbRemove !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'InvalidStateError');
        }
        mseCheck(__native.mseSbRemove(this._id, s, e));
      },
    },
    changeType: {
      configurable: true, writable: true, enumerable: true,
      value: function (type) {
        if (this._removed) throw new DOMException('SourceBuffer has been removed', 'InvalidStateError');
        const mediaType = String(type);
        if (typeof __native.mseSbChangeType !== 'function') {
          throw new DOMException('SourceBuffer is not supported', 'NotSupportedError');
        }
        mseCheck(__native.mseSbChangeType(this._id, mediaType));
        this._type = mediaType;
      },
    },
  });

  function DocumentFragment() {
    if (!(this instanceof DocumentFragment)) {
      throw new TypeError("Failed to construct 'DocumentFragment': Please use the 'new' operator.");
    }
    const id = typeof __native.createFragment === 'function' ? Number(__native.createFragment()) : -1;
    if (id < 0) {
      throw new DOMException('DocumentFragment is not supported by this host', 'NotSupportedError');
    }
    return wrapNode(id);
  }
  DocumentFragment.prototype = Object.create(NODE_PROTO);
  Object.defineProperty(DocumentFragment.prototype, 'constructor', {
    value: DocumentFragment, writable: true, enumerable: false, configurable: true,
  });
  installOwnDescriptors(DocumentFragment.prototype, NODE_PROTO, [
    'append', 'prepend', 'replaceChildren', 'children', 'firstElementChild',
    'lastElementChild', 'childElementCount',
  ]);

  function ShadowRoot() {
    throw new TypeError('Illegal constructor');
  }
  ShadowRoot.prototype = Object.create(DocumentFragment.prototype);
  Object.defineProperty(ShadowRoot.prototype, 'constructor', {
    value: ShadowRoot, writable: true, enumerable: false, configurable: true,
  });
  Object.defineProperties(ShadowRoot.prototype, {
    host: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        const host = typeof __native.shadowHost === 'function' ? Number(__native.shadowHost(id)) : -1;
        return host >= 0 ? wrapNode(host) : null;
      },
    },
    mode: {
      configurable: true, enumerable: true,
      get: function () {
        const id = nodeIdOf(this);
        const mode = typeof __native.shadowRootMode === 'function' ? __native.shadowRootMode(id) : null;
        return mode === null || mode === undefined ? 'open' : String(mode);
      },
    },
    delegatesFocus: {
      configurable: true, enumerable: true,
      get: function () { return this.__delegatesFocus === true; },
    },
    slotAssignment: {
      configurable: true, enumerable: true,
      get: function () { return this.__slotAssignment || 'named'; },
    },
    clonable: {
      configurable: true, enumerable: true,
      get: function () { return this.__clonable === true; },
    },
    serializable: {
      configurable: true, enumerable: true,
      get: function () { return this.__serializable === true; },
    },
    adoptedStyleSheets: {
      configurable: true, enumerable: true,
      get: function () { return getAdoptedStyleSheets(nodeIdOf(this)); },
      set: function (value) { setAdoptedStyleSheetsForScope(nodeIdOf(this), value); },
    },
    activeElement: {
      configurable: true, enumerable: true,
      get: function () {
        const rootId = nodeIdOf(this);
        if (typeof __native.activeElement !== 'function') return null;
        const focused = Number(__native.activeElement());
        if (focused < 0) return null;
        return treeRootId(focused) === rootId ? wrapNode(focused) : null;
      },
    },
    toString: {
      configurable: true, writable: true, enumerable: false,
      value: function () { return '[object ShadowRoot]'; },
    },
  });
  Object.defineProperties(DocumentFragment.prototype, {
    getElementById: {
      configurable: true, writable: true, enumerable: true,
      value: function (id) {
        if (id === undefined || id === null) return null;
        const rootId = nodeIdOf(this);
        const found = typeof __native.getElementByIdIn === 'function'
          ? Number(__native.getElementByIdIn(rootId, String(id)))
          : -1;
        return found >= 0 ? wrapNode(found) : null;
      },
    },
  });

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

  function Audio(src) {
    const audio = documentObj.createElement('audio');
    if (src !== undefined) audio.setAttribute('src', String(src));
    return audio;
  }
  Audio.prototype = HTMLAudioElement.prototype;
  Object.setPrototypeOf(Audio, HTMLAudioElement);
  Object.defineProperty(HTMLAudioElement.prototype, 'constructor', {
    value: HTMLAudioElement, writable: true, enumerable: false, configurable: true,
  });

  function Option(text, value, defaultSelected, selected) {
    const option = documentObj.createElement('option');
    if (text !== undefined) option.textContent = String(text);
    if (value !== undefined) option.setAttribute('value', String(value));
    if (defaultSelected) option.setAttribute('selected', '');
    if (selected) option.setAttribute('selected', '');
    return option;
  }
  Option.prototype = HTMLOptionElement.prototype;
  Object.setPrototypeOf(Option, HTMLOptionElement);
  Object.defineProperty(HTMLOptionElement.prototype, 'constructor', {
    value: HTMLOptionElement, writable: true, enumerable: false, configurable: true,
  });

  // -------------------------------------------------------------------
  // Canvas 2D
  // -------------------------------------------------------------------

  const CANVAS_COLOR_CACHE = new Map();
  const CANVAS_NAMED_COLORS = {
    transparent: [0, 0, 0, 0], black: [0, 0, 0, 255], white: [255, 255, 255, 255],
    red: [255, 0, 0, 255], green: [0, 128, 0, 255], blue: [0, 0, 255, 255],
    yellow: [255, 255, 0, 255], cyan: [0, 255, 255, 255], aqua: [0, 255, 255, 255],
    magenta: [255, 0, 255, 255], fuchsia: [255, 0, 255, 255], gray: [128, 128, 128, 255],
    grey: [128, 128, 128, 255], silver: [192, 192, 192, 255], maroon: [128, 0, 0, 255],
    olive: [128, 128, 0, 255], lime: [0, 255, 0, 255], teal: [0, 128, 128, 255],
    navy: [0, 0, 128, 255], purple: [128, 0, 128, 255], orange: [255, 165, 0, 255],
    pink: [255, 192, 203, 255], gold: [255, 215, 0, 255], coral: [255, 127, 80, 255],
    salmon: [250, 128, 114, 255], tomato: [255, 99, 71, 255], brown: [165, 42, 42, 255],
    beige: [245, 245, 220, 255], ivory: [255, 255, 240, 255], cream: [255, 253, 208, 255],
  };

  function clampByte(value) {
    const n = Number(value);
    if (!isFinite(n)) return 0;
    return Math.max(0, Math.min(255, Math.round(n)));
  }

  function clampUnit(value) {
    const n = Number(value);
    if (!isFinite(n)) return 1;
    return Math.max(0, Math.min(1, n));
  }

  function parseCanvasColor(value) {
    if (value && typeof value === 'object' && (value._isGradient || value._isPattern)) return value;
    const key = String(value === undefined || value === null ? '' : value).trim().toLowerCase();
    const cached = CANVAS_COLOR_CACHE.get(key);
    if (cached) return cached;
    let color = { r: 0, g: 0, b: 0, a: 1 };
    if (key === 'transparent') {
      color = { r: 0, g: 0, b: 0, a: 0 };
    } else if (key.charAt(0) === '#') {
      const hex = key.slice(1);
      if (hex.length === 3 || hex.length === 4) {
        const r = parseInt(hex.charAt(0) + hex.charAt(0), 16);
        const g = parseInt(hex.charAt(1) + hex.charAt(1), 16);
        const b = parseInt(hex.charAt(2) + hex.charAt(2), 16);
        const a = hex.length === 4 ? parseInt(hex.charAt(3) + hex.charAt(3), 16) / 255 : 1;
        if (isFinite(r) && isFinite(g) && isFinite(b)) color = { r: r, g: g, b: b, a: a };
      } else if (hex.length === 6 || hex.length === 8) {
        const r = parseInt(hex.slice(0, 2), 16);
        const g = parseInt(hex.slice(2, 4), 16);
        const b = parseInt(hex.slice(4, 6), 16);
        const a = hex.length === 8 ? parseInt(hex.slice(6, 8), 16) / 255 : 1;
        if (isFinite(r) && isFinite(g) && isFinite(b)) color = { r: r, g: g, b: b, a: a };
      }
    } else if (key.indexOf('rgb') === 0) {
      const open = key.indexOf('(');
      const close = key.lastIndexOf(')');
      if (open >= 0 && close > open) {
        const parts = key.slice(open + 1, close).replace(/\s*\/\s*/, ',').split(/[\s,]+/).filter(Boolean);
        if (parts.length >= 3) {
          const channel = function (part) {
            return part.endsWith('%') ? clampByte(parseFloat(part) * 2.55) : clampByte(parseFloat(part));
          };
          let alpha = 1;
          if (parts.length >= 4) {
            alpha = parts[3].endsWith('%') ? clampUnit(parseFloat(parts[3]) / 100) : clampUnit(parseFloat(parts[3]));
          }
          color = { r: channel(parts[0]), g: channel(parts[1]), b: channel(parts[2]), a: alpha };
        }
      }
    } else if (CANVAS_NAMED_COLORS[key]) {
      const c = CANVAS_NAMED_COLORS[key];
      color = { r: c[0], g: c[1], b: c[2], a: c[3] / 255 };
    }
    CANVAS_COLOR_CACHE.set(key, color);
    return color;
  }

  function canvasMatrixApply(m, x, y) {
    return [m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
  }

  function canvasMatrixInvert(m) {
    const det = m[0] * m[3] - m[1] * m[2];
    if (!isFinite(det) || Math.abs(det) < 1.0e-12) return null;
    return [
      m[3] / det,
      -m[1] / det,
      -m[2] / det,
      m[0] / det,
      (m[2] * m[5] - m[3] * m[4]) / det,
      (m[1] * m[4] - m[0] * m[5]) / det,
    ];
  }

  function canvasMatrixMultiply(a, b) {
    return [
      a[0] * b[0] + a[2] * b[1],
      a[1] * b[0] + a[3] * b[1],
      a[0] * b[2] + a[2] * b[3],
      a[1] * b[2] + a[3] * b[3],
      a[0] * b[4] + a[2] * b[5] + a[4],
      a[1] * b[4] + a[3] * b[5] + a[5],
    ];
  }

  function CanvasGradient(type, args) {
    if (!(this instanceof CanvasGradient)) {
      throw new TypeError('Illegal constructor');
    }
    defineHidden(this, '_isGradient', true, false);
    defineHidden(this, '_type', type, false);
    defineHidden(this, '_args', args, false);
    defineHidden(this, '_stops', [], true);
  }
  CanvasGradient.prototype.addColorStop = function (offset, color) {
    const value = Number(offset);
    if (!isFinite(value) || value < 0 || value > 1) {
      throw new DOMException('The color stop offset must be between 0 and 1.', 'IndexSizeError');
    }
    this._stops.push({ offset: value, color: parseCanvasColor(color) });
    this._stops.sort(function (a, b) { return a.offset - b.offset; });
  };
  CanvasGradient.prototype._colorAt = function (t) {
    const stops = this._stops;
    if (stops.length === 0) return { r: 0, g: 0, b: 0, a: 0 };
    const pos = Math.max(0, Math.min(1, t));
    if (pos <= stops[0].offset) return stops[0].color;
    if (pos >= stops[stops.length - 1].offset) return stops[stops.length - 1].color;
    for (let i = 1; i < stops.length; i++) {
      if (pos <= stops[i].offset) {
        const a = stops[i - 1];
        const b = stops[i];
        const span = b.offset - a.offset;
        const f = span <= 0 ? 0 : (pos - a.offset) / span;
        return {
          r: a.color.r + (b.color.r - a.color.r) * f,
          g: a.color.g + (b.color.g - a.color.g) * f,
          b: a.color.b + (b.color.b - a.color.b) * f,
          a: a.color.a + (b.color.a - a.color.a) * f,
        };
      }
    }
    return stops[stops.length - 1].color;
  };
  CanvasGradient.prototype._sample = function (deviceX, deviceY, inverse) {
    let ux = deviceX;
    let uy = deviceY;
    if (inverse) {
      const p = canvasMatrixApply(inverse, deviceX, deviceY);
      ux = p[0];
      uy = p[1];
    }
    const args = this._args;
    if (this._type === 'linear') {
      const x0 = args[0], y0 = args[1], x1 = args[2], y1 = args[3];
      const dx = x1 - x0, dy = y1 - y0;
      const len2 = dx * dx + dy * dy;
      const t = len2 > 0 ? ((ux - x0) * dx + (uy - y0) * dy) / len2 : 0;
      return this._colorAt(t);
    }
    const x0 = args[0], y0 = args[1], r0 = args[2], x1 = args[3], y1 = args[4], r1 = args[5];
    const dist = Math.hypot(ux - x1, uy - y1);
    const span = Math.max(0.0001, r1 - r0);
    return this._colorAt((dist - r0) / span);
  };

  function isCanvasSolidPaint(paint) {
    return !(paint && typeof paint === 'object' && (paint._isGradient || paint._isPattern));
  }

  function sampleCanvasPaint(paint, inverse, deviceX, deviceY) {
    if (paint && typeof paint === 'object' && paint._isGradient) {
      return paint._sample(deviceX, deviceY, inverse);
    }
    if (paint && typeof paint === 'object' && paint._isPattern) {
      return paint._sample(deviceX, deviceY, inverse);
    }
    return paint;
  }

  function CanvasPattern(source, repetition) {
    defineHidden(this, '_isPattern', true, false);
    defineHidden(this, '_source', source, false);
    defineHidden(this, '_repetition', repetition, false);
  }
  CanvasPattern.prototype._sample = function (deviceX, deviceY, inverse) {
    const src = this._source;
    if (!src || !src.pixels || src.width <= 0 || src.height <= 0) {
      return { r: 0, g: 0, b: 0, a: 0 };
    }
    let x = deviceX;
    let y = deviceY;
    if (inverse) {
      const p = canvasMatrixApply(inverse, deviceX, deviceY);
      x = p[0];
      y = p[1];
    }
    const rep = this._repetition;
    const w = src.width, h = src.height;
    if (rep === 'no-repeat') {
      if (x < 0 || y < 0 || x >= w || y >= h) return { r: 0, g: 0, b: 0, a: 0 };
    } else {
      if (rep === 'repeat' || rep === 'repeat-x') x = ((x % w) + w) % w;
      else if (x < 0 || x >= w) return { r: 0, g: 0, b: 0, a: 0 };
      if (rep === 'repeat' || rep === 'repeat-y') y = ((y % h) + h) % h;
      else if (y < 0 || y >= h) return { r: 0, g: 0, b: 0, a: 0 };
    }
    const ix = Math.max(0, Math.min(w - 1, Math.floor(x)));
    const iy = Math.max(0, Math.min(h - 1, Math.floor(y)));
    const idx = (iy * w + ix) * 4;
    const px = src.pixels;
    return {
      r: px[idx] / 255,
      g: px[idx + 1] / 255,
      b: px[idx + 2] / 255,
      a: px[idx + 3] / 255,
    };
  };

  function ImageData(dataOrWidth, widthOrHeight, height) {
    if (!(this instanceof ImageData)) {
      throw new TypeError("Failed to construct 'ImageData': Please use the 'new' operator.");
    }
    let width;
    let heightValue;
    let data;
    if (typeof dataOrWidth === 'number') {
      width = Math.floor(dataOrWidth);
      heightValue = Math.floor(widthOrHeight);
      if (!isFinite(width) || !isFinite(heightValue) || width < 0 || heightValue < 0) {
        throw new RangeError('ImageData dimensions must be non-negative.');
      }
      data = new Uint8ClampedArray(width * heightValue * 4);
    } else {
      data = dataOrWidth instanceof Uint8ClampedArray ? dataOrWidth : new Uint8ClampedArray(dataOrWidth);
      width = Math.floor(widthOrHeight);
      heightValue = Math.floor(height);
      if (!isFinite(width) || !isFinite(heightValue) || width < 0 || heightValue < 0 ||
          data.length !== width * heightValue * 4) {
        throw new TypeError('ImageData data length does not match dimensions.');
      }
    }
    defineHidden(this, 'width', width, false);
    defineHidden(this, 'height', heightValue, false);
    defineHidden(this, 'data', data, false);
  }
  ImageData.prototype = Object.create(Object.prototype);
  Object.defineProperty(ImageData.prototype, 'constructor', {
    value: ImageData, writable: true, enumerable: false, configurable: true,
  });

  function newCanvasState() {
    return {
      fillStyle: '#000000',
      strokeStyle: '#000000',
      fillPaint: parseCanvasColor('#000000'),
      strokePaint: parseCanvasColor('#000000'),
      lineWidth: 1,
      lineCap: 'butt',
      lineJoin: 'miter',
      miterLimit: 10,
      lineDash: [],
      lineDashOffset: 0,
      globalAlpha: 1,
      globalCompositeOperation: 'source-over',
      font: '10px sans-serif',
      textAlign: 'start',
      textBaseline: 'alphabetic',
      shadowColor: 'rgba(0, 0, 0, 0)',
      shadowBlur: 0,
      shadowOffsetX: 0,
      shadowOffsetY: 0,
      imageSmoothingEnabled: true,
      imageSmoothingQuality: 'low',
      transform: [1, 0, 0, 1, 0, 0],
      clip: null,
    };
  }

  function cloneCanvasState(state) {
    return {
      fillStyle: state.fillStyle,
      strokeStyle: state.strokeStyle,
      fillPaint: state.fillPaint,
      strokePaint: state.strokePaint,
      lineWidth: state.lineWidth,
      lineCap: state.lineCap,
      lineJoin: state.lineJoin,
      miterLimit: state.miterLimit,
      lineDash: state.lineDash.slice(),
      lineDashOffset: state.lineDashOffset,
      globalAlpha: state.globalAlpha,
      globalCompositeOperation: state.globalCompositeOperation,
      font: state.font,
      textAlign: state.textAlign,
      textBaseline: state.textBaseline,
      shadowColor: state.shadowColor,
      shadowBlur: state.shadowBlur,
      shadowOffsetX: state.shadowOffsetX,
      shadowOffsetY: state.shadowOffsetY,
      imageSmoothingEnabled: state.imageSmoothingEnabled,
      imageSmoothingQuality: state.imageSmoothingQuality,
      transform: state.transform.slice(),
      clip: state.clip ? state.clip.slice() : null,
    };
  }

  function CanvasRenderingContext2D() {
    throw new TypeError('Illegal constructor');
  }
  CanvasRenderingContext2D.prototype = Object.create(Object.prototype);
  Object.defineProperty(CanvasRenderingContext2D.prototype, 'constructor', {
    value: CanvasRenderingContext2D, writable: true, enumerable: false, configurable: true,
  });

  function createCanvas2DContext(canvas) {
    const ctx = Object.create(CanvasRenderingContext2D.prototype);
    defineHidden(ctx, 'canvas', canvas, false);
    defineHidden(ctx, '_state', newCanvasState(), true);
    defineHidden(ctx, '_stack', [], true);
    defineHidden(ctx, '_path', [], true);
    defineHidden(ctx, '_currentSubpath', null, true);
    defineHidden(ctx, '_width', 0, true);
    defineHidden(ctx, '_height', 0, true);
    defineHidden(ctx, '_pixels', new Uint8ClampedArray(0), true);
    defineHidden(ctx, '_u32', new Uint32Array(0), true);
    ctx._ensureSize();
    return ctx;
  }

  function clampCanvasDimension(value, fallback) {
    const n = Number(value);
    if (!isFinite(n)) return fallback;
    return Math.max(0, Math.min(32767, Math.floor(n)));
  }

  function readCanvasDimension(canvas, name, fallback) {
    const id = nodeIdOf(canvas);
    const raw = __native.getAttribute(id, name);
    if (raw === undefined || raw === null || String(raw).trim() === '') return fallback;
    return clampCanvasDimension(raw, fallback);
  }

  CanvasRenderingContext2D.prototype._resizeBuffer = function (width, height) {
    this._width = width;
    this._height = height;
    const len = Math.max(0, width * height * 4);
    this._pixels = new Uint8ClampedArray(len);
    this._u32 = new Uint32Array(this._pixels.buffer);
    this._state = newCanvasState();
    this._stack = [];
    this._path = [];
    this._currentSubpath = null;
    markCanvasDirty(this.canvas);
  };

  const dirtyCanvases = new Set();
  const CANVAS_MAX_DIMENSION = 16384;
  const CANVAS_MAX_BYTES = 64 * 1024 * 1024;

  function markCanvasDirty(canvas) {
    if (!canvas || typeof canvas !== 'object') return;
    const ctx = canvas.__context2d;
    if (ctx && ctx._dirty) return;
    if (ctx) ctx._dirty = true;
    dirtyCanvases.add(canvas);
    if (typeof __native.markCanvasDirty === 'function') __native.markCanvasDirty();
  }

  function flushDirtyCanvases() {
    if (dirtyCanvases.size === 0) return;
    const pending = Array.from(dirtyCanvases);
    dirtyCanvases.clear();
    if (typeof __native.commitCanvas !== 'function') return;
    for (let i = 0; i < pending.length; i++) {
      const canvas = pending[i];
      if (!canvas || typeof canvas !== 'object') continue;
      const ctx = canvas.__context2d;
      if (!ctx) continue;
      ctx._dirty = false;
      ctx._ensureSize();
      const id = nodeIdOf(canvas);
      if (id < 0) continue;
      if (ctx._width <= 0 || ctx._height <= 0 ||
          ctx._width > CANVAS_MAX_DIMENSION || ctx._height > CANVAS_MAX_DIMENSION ||
          ctx._width * ctx._height * 4 > CANVAS_MAX_BYTES) {
        continue;
      }
      __native.commitCanvas(id, ctx._width, ctx._height, ctx._pixels.buffer);
    }
  }

  CanvasRenderingContext2D.prototype._ensureSize = function () {
    const width = readCanvasDimension(this.canvas, 'width', 300);
    const height = readCanvasDimension(this.canvas, 'height', 150);
    if (width !== this._width || height !== this._height) {
      this._resizeBuffer(width, height);
    }
  };

  Object.defineProperties(CanvasRenderingContext2D.prototype, {
    fillStyle: {
      configurable: true, enumerable: true,
      get: function () { return this._state.fillStyle; },
      set: function (value) {
        this._state.fillStyle = value && typeof value === 'object' ? value : String(value);
        this._state.fillPaint = parseCanvasColor(value);
      },
    },
    strokeStyle: {
      configurable: true, enumerable: true,
      get: function () { return this._state.strokeStyle; },
      set: function (value) {
        this._state.strokeStyle = value && typeof value === 'object' ? value : String(value);
        this._state.strokePaint = parseCanvasColor(value);
      },
    },
    lineWidth: {
      configurable: true, enumerable: true,
      get: function () { return this._state.lineWidth; },
      set: function (value) {
        const n = Number(value);
        if (isFinite(n) && n > 0) this._state.lineWidth = n;
      },
    },
    lineCap: {
      configurable: true, enumerable: true,
      get: function () { return this._state.lineCap; },
      set: function (value) { this._state.lineCap = String(value); },
    },
    lineJoin: {
      configurable: true, enumerable: true,
      get: function () { return this._state.lineJoin; },
      set: function (value) { this._state.lineJoin = String(value); },
    },
    miterLimit: {
      configurable: true, enumerable: true,
      get: function () { return this._state.miterLimit; },
      set: function (value) { const n = Number(value); if (isFinite(n) && n > 0) this._state.miterLimit = n; },
    },
    lineDashOffset: {
      configurable: true, enumerable: true,
      get: function () { return this._state.lineDashOffset; },
      set: function (value) { const n = Number(value); if (isFinite(n)) this._state.lineDashOffset = n; },
    },
    globalAlpha: {
      configurable: true, enumerable: true,
      get: function () { return this._state.globalAlpha; },
      set: function (value) { this._state.globalAlpha = clampUnit(value); },
    },
    globalCompositeOperation: {
      configurable: true, enumerable: true,
      get: function () { return this._state.globalCompositeOperation; },
      set: function (value) { this._state.globalCompositeOperation = String(value); },
    },
    font: {
      configurable: true, enumerable: true,
      get: function () { return this._state.font; },
      set: function (value) { this._state.font = String(value); },
    },
    textAlign: {
      configurable: true, enumerable: true,
      get: function () { return this._state.textAlign; },
      set: function (value) { this._state.textAlign = String(value); },
    },
    textBaseline: {
      configurable: true, enumerable: true,
      get: function () { return this._state.textBaseline; },
      set: function (value) { this._state.textBaseline = String(value); },
    },
    shadowColor: {
      configurable: true, enumerable: true,
      get: function () { return this._state.shadowColor; },
      set: function (value) { this._state.shadowColor = String(value); },
    },
    shadowBlur: {
      configurable: true, enumerable: true,
      get: function () { return this._state.shadowBlur; },
      set: function (value) { const n = Number(value); if (isFinite(n) && n >= 0) this._state.shadowBlur = n; },
    },
    shadowOffsetX: {
      configurable: true, enumerable: true,
      get: function () { return this._state.shadowOffsetX; },
      set: function (value) { const n = Number(value); if (isFinite(n)) this._state.shadowOffsetX = n; },
    },
    shadowOffsetY: {
      configurable: true, enumerable: true,
      get: function () { return this._state.shadowOffsetY; },
      set: function (value) { const n = Number(value); if (isFinite(n)) this._state.shadowOffsetY = n; },
    },
    imageSmoothingEnabled: {
      configurable: true, enumerable: true,
      get: function () { return this._state.imageSmoothingEnabled; },
      set: function (value) { this._state.imageSmoothingEnabled = !!value; },
    },
    imageSmoothingQuality: {
      configurable: true, enumerable: true,
      get: function () { return this._state.imageSmoothingQuality; },
      set: function (value) { this._state.imageSmoothingQuality = String(value); },
    },
  });

  Object.defineProperties(HTMLCanvasElement.prototype, {
    width: {
      configurable: true, enumerable: true,
      get: function () { return readCanvasDimension(this, 'width', 300); },
      set: function (value) {
        const next = clampCanvasDimension(value, 300);
        setAttributeById(nodeIdOf(this), 'width', String(next));
        if (this.__context2d) this.__context2d._ensureSize();
      },
    },
    height: {
      configurable: true, enumerable: true,
      get: function () { return readCanvasDimension(this, 'height', 150); },
      set: function (value) {
        const next = clampCanvasDimension(value, 150);
        setAttributeById(nodeIdOf(this), 'height', String(next));
        if (this.__context2d) this.__context2d._ensureSize();
      },
    },
    getContext: {
      configurable: true, writable: true, enumerable: true,
      value: function (contextId, _options) {
        if (String(contextId).toLowerCase() !== '2d') return null;
        let ctx = this.__context2d;
        if (!ctx) {
          ctx = createCanvas2DContext(this);
          defineHidden(this, '__context2d', ctx, true);
        }
        ctx._ensureSize();
        return ctx;
      },
    },
    toDataURL: {
      configurable: true, writable: true, enumerable: true,
      value: function (_type, _quality) {
        const ctx = this.__context2d || this.getContext('2d');
        if (!ctx) return 'data:,';
        ctx._ensureSize();
        if (ctx._width <= 0 || ctx._height <= 0) return 'data:,';
        if (ctx._width > CANVAS_MAX_DIMENSION || ctx._height > CANVAS_MAX_DIMENSION ||
            ctx._width * ctx._height * 4 > CANVAS_MAX_BYTES) return 'data:,';
        if (typeof __native.encodePng !== 'function') return 'data:,';
        const b64 = __native.encodePng(ctx._width, ctx._height, ctx._pixels.buffer);
        if (!b64) return 'data:,';
        return 'data:image/png;base64,' + String(b64);
      },
    },
    toBlob: {
      configurable: true, writable: true, enumerable: true,
      value: function (callback, type, quality) {
        if (typeof callback !== 'function') {
          throw new TypeError("Failed to execute 'toBlob' on 'HTMLCanvasElement': The callback provided as parameter 1 is not a function.");
        }
        const dataUrl = this.toDataURL(type, quality);
        let bytes;
        if (dataUrl.indexOf('base64,') >= 0) {
          const binary = atobFn(dataUrl.slice(dataUrl.indexOf('base64,') + 7));
          bytes = new Uint8Array(binary.length);
          for (let i = 0; i < binary.length; i++) bytes[i] = binary.charCodeAt(i) & 0xFF;
        } else {
          bytes = new Uint8Array(0);
        }
        const blob = new Blob([bytes], { type: type === undefined || type === null ? 'image/png' : String(type) });
        Promise.resolve().then(function () { callback(blob); });
      },
    },
  });

  const CANVAS_LITTLE_ENDIAN = new Uint8Array(new Uint32Array([1]).buffer)[0] === 1;

  function packCanvasColor(color, alpha) {
    const r = clampByte(color.r);
    const g = clampByte(color.g);
    const b = clampByte(color.b);
    const a = clampByte((color.a === undefined ? 1 : color.a) * alpha * 255);
    if (CANVAS_LITTLE_ENDIAN) {
      return ((r | (g << 8) | (b << 16) | (a << 24)) >>> 0);
    }
    return (((r << 24) | (g << 16) | (b << 8) | a) >>> 0);
  }

  function packedOpaqueCanvasColor(color) {
    let packed = color._packed;
    if (packed === undefined) {
      packed = packCanvasColor(color, 1);
      color._packed = packed;
    }
    return packed;
  }

  CanvasRenderingContext2D.prototype._ensureSize = function () {
    const width = readCanvasDimension(this.canvas, 'width', 300);
    const height = readCanvasDimension(this.canvas, 'height', 150);
    if (width !== this._width || height !== this._height) {
      this._resizeBuffer(width, height);
    }
  };

  CanvasRenderingContext2D.prototype._clipBounds = function () {
    const clip = this._state.clip;
    if (clip) return clip;
    return [0, 0, this._width, this._height];
  };

  CanvasRenderingContext2D.prototype._blendPixel = function (x, y, color, alpha) {
    if (x < 0 || y < 0 || x >= this._width || y >= this._height) return;
    const clip = this._state.clip;
    if (clip && (x < clip[0] || y < clip[1] || x >= clip[2] || y >= clip[3])) return;
    const sa = clampUnit((color.a === undefined ? 1 : color.a) * alpha);
    if (sa <= 0) return;
    const idx = (y * this._width + x) * 4;
    const pixels = this._pixels;
    const op = this._state.globalCompositeOperation;
    if (op === 'lighter') {
      pixels[idx] = Math.min(255, pixels[idx] + color.r * sa);
      pixels[idx + 1] = Math.min(255, pixels[idx + 1] + color.g * sa);
      pixels[idx + 2] = Math.min(255, pixels[idx + 2] + color.b * sa);
      pixels[idx + 3] = Math.min(255, pixels[idx + 3] + 255 * sa);
      return;
    }
    if (sa >= 0.999) {
      pixels[idx] = clampByte(color.r);
      pixels[idx + 1] = clampByte(color.g);
      pixels[idx + 2] = clampByte(color.b);
      pixels[idx + 3] = 255;
      return;
    }
    const da = pixels[idx + 3] / 255;
    const outA = sa + da * (1 - sa);
    if (outA <= 0) {
      pixels[idx] = 0;
      pixels[idx + 1] = 0;
      pixels[idx + 2] = 0;
      pixels[idx + 3] = 0;
      return;
    }
    const inv = 1 / outA;
    pixels[idx] = clampByte((color.r * sa + pixels[idx] * da * (1 - sa)) * inv);
    pixels[idx + 1] = clampByte((color.g * sa + pixels[idx + 1] * da * (1 - sa)) * inv);
    pixels[idx + 2] = clampByte((color.b * sa + pixels[idx + 2] * da * (1 - sa)) * inv);
    pixels[idx + 3] = clampByte(outA * 255);
  };

  function canvasOpCode(op) {
    if (op === 'lighter') return 1;
    if (op === 'copy') return 2;
    return 0;
  }

  CanvasRenderingContext2D.prototype._fillDeviceRect = function (x0, y0, x1, y1, paint, alpha) {
    let ix0 = Math.floor(x0);
    let iy0 = Math.floor(y0);
    let ix1 = Math.ceil(x1);
    let iy1 = Math.ceil(y1);
    const clip = this._state.clip;
    if (clip) {
      if (ix0 < clip[0]) ix0 = clip[0];
      if (iy0 < clip[1]) iy0 = clip[1];
      if (ix1 > clip[2]) ix1 = clip[2];
      if (iy1 > clip[3]) iy1 = clip[3];
    } else {
      if (ix0 < 0) ix0 = 0;
      if (iy0 < 0) iy0 = 0;
      if (ix1 > this._width) ix1 = this._width;
      if (iy1 > this._height) iy1 = this._height;
    }
    if (ix1 <= ix0 || iy1 <= iy0) return;
    const solid = isCanvasSolidPaint(paint);
    if (solid && typeof __native.canvasFillRect === 'function') {
      const sa = Math.max(0, Math.min(1, paint.a * alpha));
      __native.canvasFillRect(
        this._pixels.buffer,
        [this._width, this._height, ix0, iy0, ix1, iy1, canvasOpCode(this._state.globalCompositeOperation)],
        [paint.r | 0, paint.g | 0, paint.b | 0, sa]
      );
      return;
    }
    if (solid && alpha * paint.a >= 0.999 && this._state.globalCompositeOperation !== 'lighter') {
      const packed = packedOpaqueCanvasColor(paint);
      for (let y = iy0; y < iy1; y++) {
        this._u32.fill(packed, y * this._width + ix0, y * this._width + ix1);
      }
      return;
    }
    const inverse = solid ? null : canvasMatrixInvert(this._state.transform);
    for (let y = iy0; y < iy1; y++) {
      const cy = y + 0.5;
      for (let x = ix0; x < ix1; x++) {
        const color = sampleCanvasPaint(paint, inverse, x + 0.5, cy);
        this._blendPixel(x, y, color, alpha);
      }
    }
  };

  CanvasRenderingContext2D.prototype._fillPolygonsDevice = function (polygons, paint, alpha) {
    if (polygons.length === 0) return;
    const solid = isCanvasSolidPaint(paint);
    if (solid && typeof __native.canvasFillPolygons === 'function') {
      const coords = [];
      const counts = [];
      for (let p = 0; p < polygons.length; p++) {
        const pts = polygons[p];
        if (!pts || pts.length < 3) continue;
        counts.push(pts.length);
        for (let i = 0; i < pts.length; i++) {
          coords.push(pts[i][0], pts[i][1]);
        }
      }
      if (counts.length > 0) {
        const sa = Math.max(0, Math.min(1, paint.a * alpha));
        const clip = this._clipBounds();
        __native.canvasFillPolygons(
          this._pixels.buffer,
          [this._width, this._height, clip[0], clip[1], clip[2], clip[3], canvasOpCode(this._state.globalCompositeOperation)],
          coords,
          counts,
          [paint.r | 0, paint.g | 0, paint.b | 0, sa]
        );
      }
      return;
    }
    const edges = [];
    let minY = Infinity;
    let maxY = -Infinity;
    for (let p = 0; p < polygons.length; p++) {
      const pts = polygons[p];
      if (!pts || pts.length < 3) continue;
      for (let i = 0; i < pts.length; i++) {
        const a = pts[i];
        const b = pts[(i + 1) % pts.length];
        if (!isFinite(a[0]) || !isFinite(a[1]) || !isFinite(b[0]) || !isFinite(b[1])) continue;
        edges.push([a[0], a[1], b[0], b[1]]);
        if (a[1] < minY) minY = a[1];
        if (a[1] > maxY) maxY = a[1];
        if (b[1] < minY) minY = b[1];
        if (b[1] > maxY) maxY = b[1];
      }
    }
    if (edges.length === 0) return;
    const clip = this._clipBounds();
    const yStart = Math.max(clip[1], Math.floor(minY));
    const yEnd = Math.min(clip[3], Math.ceil(maxY));
    if (yEnd <= yStart) return;
    const inverse = solid ? null : canvasMatrixInvert(this._state.transform);
    const packed = solid && alpha * paint.a >= 0.999 && this._state.globalCompositeOperation !== 'lighter'
      ? packedOpaqueCanvasColor(paint)
      : 0;
    for (let y = yStart; y < yEnd; y++) {
      const cy = y + 0.5;
      const xs = [];
      for (let e = 0; e < edges.length; e++) {
        const edge = edges[e];
        const ay = edge[1], by = edge[3];
        if ((ay <= cy && by > cy) || (by <= cy && ay > cy)) {
          const t = (cy - ay) / (by - ay);
          xs.push(edge[0] + (edge[2] - edge[0]) * t);
        }
      }
      if (xs.length < 2) continue;
      xs.sort(function (a, b) { return a - b; });
      for (let i = 0; i + 1 < xs.length; i += 2) {
        const xStart = Math.max(clip[0], Math.floor(xs[i]));
        const xEnd = Math.min(clip[2], Math.ceil(xs[i + 1]));
        if (xEnd <= xStart) continue;
        if (packed !== 0) {
          this._u32.fill(packed, y * this._width + xStart, y * this._width + xEnd);
        } else {
          for (let x = xStart; x < xEnd; x++) {
            const color = sampleCanvasPaint(paint, inverse, x + 0.5, cy);
            this._blendPixel(x, y, color, alpha);
          }
        }
      }
    }
  };

  CanvasRenderingContext2D.prototype._strokeSegmentsDevice = function (segments, paint, alpha, lineWidth) {
    if (segments.length === 0) return;
    const clip = this._clipBounds();
    const solid = isCanvasSolidPaint(paint);
    if (solid && typeof __native.canvasStrokeSegments === 'function') {
      const flat = [];
      for (let s = 0; s < segments.length; s++) {
        const seg = segments[s];
        flat.push(seg[0], seg[1], seg[2], seg[3]);
      }
      const sa = Math.max(0, Math.min(1, paint.a * alpha));
      __native.canvasStrokeSegments(
        this._pixels.buffer,
        [this._width, this._height, clip[0], clip[1], clip[2], clip[3], canvasOpCode(this._state.globalCompositeOperation)],
        flat,
        [lineWidth, paint.r | 0, paint.g | 0, paint.b | 0, sa]
      );
      return;
    }
    const half = Math.max(0.5, lineWidth * 0.5);
    const inverse = solid ? null : canvasMatrixInvert(this._state.transform);
    for (let s = 0; s < segments.length; s++) {
      const seg = segments[s];
      const x0 = seg[0], y0 = seg[1], x1 = seg[2], y1 = seg[3];
      const minX = Math.max(clip[0], Math.floor(Math.min(x0, x1) - half - 1));
      const maxX = Math.min(clip[2], Math.ceil(Math.max(x0, x1) + half + 1));
      const minY = Math.max(clip[1], Math.floor(Math.min(y0, y1) - half - 1));
      const maxY = Math.min(clip[3], Math.ceil(Math.max(y0, y1) + half + 1));
      const dx = x1 - x0, dy = y1 - y0;
      const len2 = dx * dx + dy * dy;
      for (let y = minY; y < maxY; y++) {
        const py = y + 0.5;
        for (let x = minX; x < maxX; x++) {
          const px = x + 0.5;
          let t = len2 > 0 ? ((px - x0) * dx + (py - y0) * dy) / len2 : 0;
          if (t < 0) t = 0; else if (t > 1) t = 1;
          const cx = x0 + dx * t;
          const cy = y0 + dy * t;
          if ((px - cx) * (px - cx) + (py - cy) * (py - cy) <= half * half) {
            const color = sampleCanvasPaint(paint, inverse, px, py);
            this._blendPixel(x, y, color, alpha);
          }
        }
      }
    }
  };

  CanvasRenderingContext2D.prototype._transformSubpaths = function (subpaths) {
    const m = this._state.transform;
    const out = [];
    for (let i = 0; i < subpaths.length; i++) {
      const pts = subpaths[i].points;
      const transformed = [];
      for (let j = 0; j < pts.length; j++) {
        transformed.push(canvasMatrixApply(m, pts[j][0], pts[j][1]));
      }
      out.push(transformed);
    }
    return out;
  };

  CanvasRenderingContext2D.prototype._pathBoundsDevice = function (subpaths) {
    const m = this._state.transform;
    const paths = subpaths || this._path;
    let minX = Infinity, minY = Infinity, maxX = -Infinity, maxY = -Infinity;
    for (let i = 0; i < paths.length; i++) {
      const pts = paths[i].points;
      for (let j = 0; j < pts.length; j++) {
        const p = canvasMatrixApply(m, pts[j][0], pts[j][1]);
        if (!isFinite(p[0]) || !isFinite(p[1])) continue;
        if (p[0] < minX) minX = p[0];
        if (p[0] > maxX) maxX = p[0];
        if (p[1] < minY) minY = p[1];
        if (p[1] > maxY) maxY = p[1];
      }
    }
    if (!isFinite(minX) || !isFinite(minY)) return null;
    return [minX, minY, maxX, maxY];
  };

  CanvasRenderingContext2D.prototype.getTransform = function () {
    const m = this._state.transform;
    return {
      a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5],
      m11: m[0], m12: m[1], m21: m[2], m22: m[3], m41: m[4], m42: m[5],
      m13: 0, m14: 0, m23: 0, m24: 0, m31: 0, m32: 0, m33: 1, m34: 0, m43: 0, m44: 1,
      is2D: true,
      isIdentity: m[0] === 1 && m[1] === 0 && m[2] === 0 && m[3] === 1 && m[4] === 0 && m[5] === 0,
    };
  };
  CanvasRenderingContext2D.prototype.setTransform = function (a, b, c, d, e, f) {
    this._state.transform = [Number(a) || 0, Number(b) || 0, Number(c) || 0, Number(d) || 0, Number(e) || 0, Number(f) || 0];
  };
  CanvasRenderingContext2D.prototype.resetTransform = function () {
    this._state.transform = [1, 0, 0, 1, 0, 0];
  };
  CanvasRenderingContext2D.prototype.reset = function () {
    this._ensureSize();
    this._resizeBuffer(this._width, this._height);
  };
  CanvasRenderingContext2D.prototype.transform = function (a, b, c, d, e, f) {
    this._state.transform = canvasMatrixMultiply(this._state.transform, [
      Number(a) || 0, Number(b) || 0, Number(c) || 0, Number(d) || 0, Number(e) || 0, Number(f) || 0,
    ]);
  };
  CanvasRenderingContext2D.prototype.translate = function (x, y) {
    this._state.transform = canvasMatrixMultiply(this._state.transform, [1, 0, 0, 1, Number(x) || 0, Number(y) || 0]);
  };
  CanvasRenderingContext2D.prototype.scale = function (x, y) {
    this._state.transform = canvasMatrixMultiply(this._state.transform, [Number(x) || 0, 0, 0, Number(y) || 0, 0, 0]);
  };
  CanvasRenderingContext2D.prototype.rotate = function (angle) {
    const a = Number(angle) || 0;
    const c = Math.cos(a), s = Math.sin(a);
    this._state.transform = canvasMatrixMultiply(this._state.transform, [c, s, -s, c, 0, 0]);
  };
  CanvasRenderingContext2D.prototype.save = function () {
    this._stack.push(cloneCanvasState(this._state));
  };
  CanvasRenderingContext2D.prototype.restore = function () {
    const prev = this._stack.pop();
    if (prev) this._state = prev;
  };

  CanvasRenderingContext2D.prototype.clearRect = function (x, y, w, h) {
    const x0 = Number(x), y0 = Number(y), ww = Number(w), hh = Number(h);
    if (!isFinite(x0) || !isFinite(y0) || !isFinite(ww) || !isFinite(hh) || ww === 0 || hh === 0) return;
    const m = this._state.transform;
    const p0 = canvasMatrixApply(m, x0, y0);
    const p1 = canvasMatrixApply(m, x0 + ww, y0);
    const p2 = canvasMatrixApply(m, x0 + ww, y0 + hh);
    const p3 = canvasMatrixApply(m, x0, y0 + hh);
    const minX = Math.max(0, Math.floor(Math.min(p0[0], p1[0], p2[0], p3[0])));
    const maxX = Math.min(this._width, Math.ceil(Math.max(p0[0], p1[0], p2[0], p3[0])));
    const minY = Math.max(0, Math.floor(Math.min(p0[1], p1[1], p2[1], p3[1])));
    const maxY = Math.min(this._height, Math.ceil(Math.max(p0[1], p1[1], p2[1], p3[1])));
    for (let py = minY; py < maxY; py++) {
      this._u32.fill(0, py * this._width + minX, py * this._width + maxX);
    }
    markCanvasDirty(this.canvas);
  };

  CanvasRenderingContext2D.prototype.fillRect = function (x, y, w, h) {
    const x0 = Number(x), y0 = Number(y), ww = Number(w), hh = Number(h);
    if (!isFinite(x0) || !isFinite(y0) || !isFinite(ww) || !isFinite(hh) || ww === 0 || hh === 0) return;
    const state = this._state;
    const paint = state.fillPaint;
    const alpha = state.globalAlpha;
    const m = state.transform;
    if (m[1] === 0 && m[2] === 0) {
      let xa = m[0] * x0 + m[4];
      let xb = m[0] * (x0 + ww) + m[4];
      let ya = m[3] * y0 + m[5];
      let yb = m[3] * (y0 + hh) + m[5];
      if (xa > xb) { const tmp = xa; xa = xb; xb = tmp; }
      if (ya > yb) { const tmp = ya; ya = yb; yb = tmp; }
      let ix0 = Math.floor(xa);
      let iy0 = Math.floor(ya);
      let ix1 = Math.ceil(xb);
      let iy1 = Math.ceil(yb);
      const clip = state.clip;
      if (clip) {
        if (ix0 < clip[0]) ix0 = clip[0];
        if (iy0 < clip[1]) iy0 = clip[1];
        if (ix1 > clip[2]) ix1 = clip[2];
        if (iy1 > clip[3]) iy1 = clip[3];
      } else {
        if (ix0 < 0) ix0 = 0;
        if (iy0 < 0) iy0 = 0;
        if (ix1 > this._width) ix1 = this._width;
        if (iy1 > this._height) iy1 = this._height;
      }
      if (ix1 <= ix0 || iy1 <= iy0) return;
      if (isCanvasSolidPaint(paint) &&
          alpha * paint.a >= 0.999 && state.globalCompositeOperation !== 'lighter') {
        const packed = packedOpaqueCanvasColor(paint);
        const u32 = this._u32;
        const width = this._width;
        if (ix1 - ix0 <= 8) {
          for (let y = iy0; y < iy1; y++) {
            const row = y * width;
            for (let x = ix0; x < ix1; x++) u32[row + x] = packed;
          }
        } else {
          for (let y = iy0; y < iy1; y++) u32.fill(packed, y * width + ix0, y * width + ix1);
        }
        markCanvasDirty(this.canvas);
        return;
      }
      this._fillDeviceRect(ix0, iy0, ix1, iy1, paint, alpha);
      markCanvasDirty(this.canvas);
      return;
    }
    const p0 = canvasMatrixApply(m, x0, y0);
    const p1 = canvasMatrixApply(m, x0 + ww, y0);
    const p2 = canvasMatrixApply(m, x0 + ww, y0 + hh);
    const p3 = canvasMatrixApply(m, x0, y0 + hh);
    this._fillPolygonsDevice([[p0, p1, p2, p3]], paint, alpha);
    markCanvasDirty(this.canvas);
  };

  CanvasRenderingContext2D.prototype.strokeRect = function (x, y, w, h) {
    const oldPath = this._path;
    const oldCurrent = this._currentSubpath;
    this._path = [];
    this._currentSubpath = null;
    this.rect(x, y, w, h);
    this.stroke();
    this._path = oldPath;
    this._currentSubpath = oldCurrent;
  };

  CanvasRenderingContext2D.prototype.beginPath = function () {
    this._path = [];
    this._currentSubpath = null;
  };
  CanvasRenderingContext2D.prototype.moveTo = function (x, y) {
    const sub = { points: [[Number(x) || 0, Number(y) || 0]], closed: false };
    this._path.push(sub);
    this._currentSubpath = sub;
  };
  CanvasRenderingContext2D.prototype.lineTo = function (x, y) {
    if (!this._currentSubpath) {
      this.moveTo(x, y);
      return;
    }
    this._currentSubpath.points.push([Number(x) || 0, Number(y) || 0]);
  };
  CanvasRenderingContext2D.prototype.closePath = function () {
    if (this._currentSubpath) this._currentSubpath.closed = true;
  };
  CanvasRenderingContext2D.prototype.rect = function (x, y, w, h) {
    const x0 = Number(x) || 0, y0 = Number(y) || 0, ww = Number(w) || 0, hh = Number(h) || 0;
    const sub = {
      points: [[x0, y0], [x0 + ww, y0], [x0 + ww, y0 + hh], [x0, y0 + hh]],
      closed: true,
    };
    this._path.push(sub);
    this._currentSubpath = sub;
  };
  CanvasRenderingContext2D.prototype.roundRect = function (x, y, w, h, radii) {
    const x0 = Number(x) || 0, y0 = Number(y) || 0, ww = Number(w) || 0, hh = Number(h) || 0;
    let r = 0;
    if (Array.isArray(radii)) r = Number(radii[0]) || 0;
    else r = Number(radii) || 0;
    r = Math.max(0, Math.min(Math.abs(ww) / 2, Math.abs(hh) / 2, r));
    if (r <= 0) {
      this.rect(x0, y0, ww, hh);
      return;
    }
    const sub = { points: [], closed: true };
    const corners = [
      [x0 + ww - r, y0 + r, -Math.PI / 2, 0],
      [x0 + ww - r, y0 + hh - r, 0, Math.PI / 2],
      [x0 + r, y0 + hh - r, Math.PI / 2, Math.PI],
      [x0 + r, y0 + r, Math.PI, Math.PI * 1.5],
    ];
    sub.points.push([x0 + r, y0]);
    for (let c = 0; c < corners.length; c++) {
      const corner = corners[c];
      for (let i = 0; i <= 6; i++) {
        const a = corner[2] + (corner[3] - corner[2]) * (i / 6);
        sub.points.push([corner[0] + Math.cos(a) * r, corner[1] + Math.sin(a) * r]);
      }
    }
    this._path.push(sub);
    this._currentSubpath = sub;
  };
  CanvasRenderingContext2D.prototype.arc = function (cx, cy, r, start, end, ccw) {
    const x = Number(cx) || 0, y = Number(cy) || 0, radius = Math.max(0, Number(r) || 0);
    let a0 = Number(start) || 0;
    let a1 = Number(end) || 0;
    const anticlockwise = !!ccw;
    let sweep = a1 - a0;
    if (!anticlockwise && sweep < 0) sweep += Math.PI * 2;
    if (anticlockwise && sweep > 0) sweep -= Math.PI * 2;
    if (sweep === 0) sweep = Math.PI * 2;
    const steps = Math.max(8, Math.ceil(Math.abs(sweep) / (Math.PI / 12)));
    if (!this._currentSubpath) this.moveTo(x + Math.cos(a0) * radius, y + Math.sin(a0) * radius);
    for (let i = 1; i <= steps; i++) {
      const a = a0 + sweep * (i / steps);
      this.lineTo(x + Math.cos(a) * radius, y + Math.sin(a) * radius);
    }
  };
  CanvasRenderingContext2D.prototype.ellipse = function (cx, cy, rx, ry, rotation, start, end, ccw) {
    const x = Number(cx) || 0, y = Number(cy) || 0;
    const rx0 = Number(rx) || 0, ry0 = Number(ry) || 0;
    const rot = Number(rotation) || 0;
    let a0 = Number(start) || 0;
    let a1 = Number(end) || 0;
    const anticlockwise = !!ccw;
    let sweep = a1 - a0;
    if (!anticlockwise && sweep < 0) sweep += Math.PI * 2;
    if (anticlockwise && sweep > 0) sweep -= Math.PI * 2;
    if (sweep === 0) sweep = Math.PI * 2;
    const steps = Math.max(8, Math.ceil(Math.abs(sweep) / (Math.PI / 12)));
    const cosR = Math.cos(rot), sinR = Math.sin(rot);
    const pointAt = function (a) {
      const px = Math.cos(a) * rx0;
      const py = Math.sin(a) * ry0;
      return [x + px * cosR - py * sinR, y + px * sinR + py * cosR];
    };
    if (!this._currentSubpath) {
      const first = pointAt(a0);
      this.moveTo(first[0], first[1]);
    }
    for (let i = 1; i <= steps; i++) {
      const p = pointAt(a0 + sweep * (i / steps));
      this.lineTo(p[0], p[1]);
    }
  };
  CanvasRenderingContext2D.prototype.arcTo = function (x1, y1, x2, y2, r) {
    this.lineTo(Number(x1) || 0, Number(y1) || 0);
    this.lineTo(Number(x2) || 0, Number(y2) || 0);
  };
  CanvasRenderingContext2D.prototype.quadraticCurveTo = function (cpx, cpy, x, y) {
    const cur = this._currentSubpath && this._currentSubpath.points.length
      ? this._currentSubpath.points[this._currentSubpath.points.length - 1]
      : [0, 0];
    const p0x = cur[0], p0y = cur[1];
    const c1x = Number(cpx) || 0, c1y = Number(cpy) || 0;
    const p1x = Number(x) || 0, p1y = Number(y) || 0;
    for (let i = 1; i <= 12; i++) {
      const t = i / 12, u = 1 - t;
      this.lineTo(u * u * p0x + 2 * u * t * c1x + t * t * p1x, u * u * p0y + 2 * u * t * c1y + t * t * p1y);
    }
  };
  CanvasRenderingContext2D.prototype.bezierCurveTo = function (cp1x, cp1y, cp2x, cp2y, x, y) {
    const cur = this._currentSubpath && this._currentSubpath.points.length
      ? this._currentSubpath.points[this._currentSubpath.points.length - 1]
      : [0, 0];
    const p0x = cur[0], p0y = cur[1];
    const c1x = Number(cp1x) || 0, c1y = Number(cp1y) || 0;
    const c2x = Number(cp2x) || 0, c2y = Number(cp2y) || 0;
    const p1x = Number(x) || 0, p1y = Number(y) || 0;
    for (let i = 1; i <= 16; i++) {
      const t = i / 16, u = 1 - t;
      const b0 = u * u * u, b1 = 3 * u * u * t, b2 = 3 * u * t * t, b3 = t * t * t;
      this.lineTo(b0 * p0x + b1 * c1x + b2 * c2x + b3 * p1x, b0 * p0y + b1 * c1y + b2 * c2y + b3 * p1y);
    }
  };
  CanvasRenderingContext2D.prototype.clip = function (path) {
    const subpaths = path && path._subpaths ? path._subpaths : this._path;
    const bounds = this._pathBoundsDevice(subpaths);
    if (!bounds) return;
    const clip = this._state.clip || [0, 0, this._width, this._height];
    this._state.clip = [
      Math.max(clip[0], Math.floor(bounds[0])),
      Math.max(clip[1], Math.floor(bounds[1])),
      Math.min(clip[2], Math.ceil(bounds[2])),
      Math.min(clip[3], Math.ceil(bounds[3])),
    ];
  };
  CanvasRenderingContext2D.prototype.fill = function (path) {
    const subpaths = path && path._subpaths ? path._subpaths : this._path;
    const polygons = this._transformSubpaths(subpaths);
    this._fillPolygonsDevice(polygons, this._state.fillPaint, this._state.globalAlpha);
    markCanvasDirty(this.canvas);
  };
  CanvasRenderingContext2D.prototype.stroke = function (path) {
    const m = this._state.transform;
    const det = Math.abs(m[0] * m[3] - m[1] * m[2]);
    const scale = Math.sqrt(det);
    const segments = [];
    const subpaths = path && path._subpaths ? path._subpaths : this._path;
    for (let i = 0; i < subpaths.length; i++) {
      const sub = subpaths[i];
      const pts = sub.points;
      if (pts.length === 0) continue;
      const transformed = [];
      for (let j = 0; j < pts.length; j++) transformed.push(canvasMatrixApply(m, pts[j][0], pts[j][1]));
      if (transformed.length === 1) {
        segments.push([transformed[0][0], transformed[0][1], transformed[0][0] + 0.01, transformed[0][1]]);
        continue;
      }
      for (let j = 0; j + 1 < transformed.length; j++) {
        segments.push([transformed[j][0], transformed[j][1], transformed[j + 1][0], transformed[j + 1][1]]);
      }
      if (sub.closed) {
        const last = transformed[transformed.length - 1];
        const first = transformed[0];
        segments.push([last[0], last[1], first[0], first[1]]);
      }
    }
    this._strokeSegmentsDevice(segments, this._state.strokePaint, this._state.globalAlpha, this._state.lineWidth * scale);
    markCanvasDirty(this.canvas);
  };
  CanvasRenderingContext2D.prototype.createPattern = function (image, repetition) {
    const rep = repetition === undefined || repetition === null ? 'repeat' : String(repetition);
    if (rep !== 'repeat' && rep !== 'repeat-x' && rep !== 'repeat-y' && rep !== 'no-repeat') {
      throw new TypeError("Failed to execute 'createPattern' on 'CanvasRenderingContext2D': The provided value is not a valid enum value of type CanvasFillRule.");
    }
    const src = canvasSourcePixels(image);
    if (!src || src.width <= 0 || src.height <= 0) return null;
    return new CanvasPattern(src, rep);
  };
  CanvasRenderingContext2D.prototype.setLineDash = function (segments) {
    if (!Array.isArray(segments)) throw new TypeError('setLineDash requires an array');
    this._state.lineDash = segments.map(function (v) { return Number(v) || 0; });
  };
  CanvasRenderingContext2D.prototype.getLineDash = function () {
    return this._state.lineDash.slice();
  };

  CanvasRenderingContext2D.prototype.createLinearGradient = function (x0, y0, x1, y1) {
    return new CanvasGradient('linear', [Number(x0) || 0, Number(y0) || 0, Number(x1) || 0, Number(y1) || 0]);
  };
  CanvasRenderingContext2D.prototype.createRadialGradient = function (x0, y0, r0, x1, y1, r1) {
    return new CanvasGradient('radial', [
      Number(x0) || 0, Number(y0) || 0, Math.max(0, Number(r0) || 0),
      Number(x1) || 0, Number(y1) || 0, Math.max(0, Number(r1) || 0),
    ]);
  };

  function canvasSourcePixels(source) {
    if (!source || typeof source !== 'object') return null;
    if (source._pixels && typeof source._width === 'number') {
      return { pixels: source._pixels, width: source._width, height: source._height };
    }
    if (source.data && typeof source.width === 'number' && typeof source.height === 'number' &&
        typeof source.data.length === 'number') {
      return { pixels: source.data, width: source.width, height: source.height };
    }
    if (source.canvas && typeof source.canvas.getContext === 'function') {
      return canvasSourcePixels(source.canvas);
    }
    if (typeof source.getContext === 'function') {
      const sourceCtx = source.getContext('2d');
      if (sourceCtx) return { pixels: sourceCtx._pixels, width: sourceCtx._width, height: sourceCtx._height };
    }
    return null;
  }

  CanvasRenderingContext2D.prototype.drawImage = function (source) {
    const src = canvasSourcePixels(source);
    if (!src || src.width <= 0 || src.height <= 0) return;
    let sx = 0, sy = 0, sw = src.width, sh = src.height;
    let dx = 0, dy = 0, dw = src.width, dh = src.height;
    if (arguments.length === 3) {
      dx = Number(arguments[1]) || 0;
      dy = Number(arguments[2]) || 0;
      dw = sw; dh = sh;
    } else if (arguments.length === 5) {
      dx = Number(arguments[1]) || 0;
      dy = Number(arguments[2]) || 0;
      dw = Number(arguments[3]) || 0;
      dh = Number(arguments[4]) || 0;
    } else if (arguments.length >= 9) {
      sx = Number(arguments[1]) || 0;
      sy = Number(arguments[2]) || 0;
      sw = Number(arguments[3]) || 0;
      sh = Number(arguments[4]) || 0;
      dx = Number(arguments[5]) || 0;
      dy = Number(arguments[6]) || 0;
      dw = Number(arguments[7]) || 0;
      dh = Number(arguments[8]) || 0;
    } else {
      return;
    }
    if (!isFinite(dx) || !isFinite(dy) || !isFinite(dw) || !isFinite(dh) ||
        sw <= 0 || sh <= 0 || dw === 0 || dh === 0) return;
    const m = this._state.transform;
    const inverse = canvasMatrixInvert(m);
    if (!inverse) return;
    const corners = [
      canvasMatrixApply(m, dx, dy),
      canvasMatrixApply(m, dx + dw, dy),
      canvasMatrixApply(m, dx + dw, dy + dh),
      canvasMatrixApply(m, dx, dy + dh),
    ];
    const clip = this._clipBounds();
    const minX = Math.max(clip[0], Math.floor(Math.min(corners[0][0], corners[1][0], corners[2][0], corners[3][0])));
    const maxX = Math.min(clip[2], Math.ceil(Math.max(corners[0][0], corners[1][0], corners[2][0], corners[3][0])));
    const minY = Math.max(clip[1], Math.floor(Math.min(corners[0][1], corners[1][1], corners[2][1], corners[3][1])));
    const maxY = Math.min(clip[3], Math.ceil(Math.max(corners[0][1], corners[1][1], corners[2][1], corners[3][1])));
    const alpha = this._state.globalAlpha;
    const srcPixels = src.pixels;
    const srcWidth = src.width;
    const srcHeight = src.height;
    if (typeof __native.canvasBlitImage === 'function' &&
        srcPixels && srcPixels.buffer instanceof ArrayBuffer) {
      const srcBuf = (srcPixels.byteOffset === 0 && srcPixels.byteLength >= srcWidth * srcHeight * 4)
        ? srcPixels.buffer
        : srcPixels.buffer.slice(srcPixels.byteOffset, srcPixels.byteOffset + srcPixels.byteLength);
      if (__native.canvasBlitImage(
        this._pixels.buffer,
        srcBuf,
        [this._width, this._height, srcWidth, srcHeight, clip[0], clip[1], clip[2], clip[3], minX, minY, maxX, maxY, canvasOpCode(this._state.globalCompositeOperation)],
        [sx, sy, sw, sh, dx, dy, dw, dh, inverse[0], inverse[1], inverse[2], inverse[3], inverse[4], inverse[5]],
        alpha
      )) {
        markCanvasDirty(this.canvas);
        return;
      }
    }
    const axisAligned = m[1] === 0 && m[2] === 0;
    const srcU32 = axisAligned && alpha >= 0.999 && this._state.globalCompositeOperation !== 'lighter'
      ? new Uint32Array(srcPixels.buffer, srcPixels.byteOffset, Math.floor(srcPixels.byteLength / 4))
      : null;
    for (let y = minY; y < maxY; y++) {
      const py = y + 0.5;
      for (let x = minX; x < maxX; x++) {
        const px = x + 0.5;
        let ux;
        let uy;
        if (axisAligned) {
          ux = (px - m[4]) / m[0];
          uy = (py - m[5]) / m[3];
        } else {
          const u = canvasMatrixApply(inverse, px, py);
          ux = u[0];
          uy = u[1];
        }
        if (ux < dx || ux >= dx + dw || uy < dy || uy >= dy + dh) continue;
        let sxp = sx + (ux - dx) / dw * sw;
        let syp = sy + (uy - dy) / dh * sh;
        sxp = Math.max(0, Math.min(srcWidth - 1, Math.floor(sxp)));
        syp = Math.max(0, Math.min(srcHeight - 1, Math.floor(syp)));
        const sidx = syp * srcWidth + sxp;
        if (srcU32) {
          const value = srcU32[sidx];
          const sa = CANVAS_LITTLE_ENDIAN ? (value >>> 24) : (value & 255);
          if (sa === 255) {
            const clipState = this._state.clip;
            if (!clipState || (x >= clipState[0] && y >= clipState[1] && x < clipState[2] && y < clipState[3])) {
              this._u32[y * this._width + x] = value;
            }
            continue;
          }
          if (sa === 0) continue;
        }
        const pidx = sidx * 4;
        const sa = srcPixels[pidx + 3];
        if (sa === 0) continue;
        const color = {
          r: srcPixels[pidx], g: srcPixels[pidx + 1], b: srcPixels[pidx + 2], a: sa / 255,
        };
        this._blendPixel(x, y, color, alpha);
      }
    }
    markCanvasDirty(this.canvas);
  };

  function parseCanvasFontSize(font) {
    const match = /([0-9]+(?:\.[0-9]+)?)px/i.exec(String(font || ''));
    const size = match ? parseFloat(match[1]) : 10;
    return isFinite(size) && size > 0 ? size : 10;
  }

  const CANVAS_GLYPHS = {
    ' ': '00000/00000/00000/00000/00000/00000/00000',
    '0': '01110/10001/10011/10101/11001/10001/01110',
    '1': '00100/01100/00100/00100/00100/00100/01110',
    '2': '01110/10001/00001/00010/00100/01000/11111',
    '3': '11111/00010/00100/00010/00001/10001/01110',
    '4': '00010/00110/01010/10010/11111/00010/00010',
    '5': '11111/10000/11110/00001/00001/10001/01110',
    '6': '00110/01000/10000/11110/10001/10001/01110',
    '7': '11111/00001/00010/00100/01000/01000/01000',
    '8': '01110/10001/10001/01110/10001/10001/01110',
    '9': '01110/10001/10001/01111/00001/00010/01100',
    'A': '01110/10001/10001/11111/10001/10001/10001',
    'B': '11110/10001/10001/11110/10001/10001/11110',
    'C': '01110/10001/10000/10000/10000/10001/01110',
    'D': '11100/10010/10001/10001/10001/10010/11100',
    'E': '11111/10000/10000/11110/10000/10000/11111',
    'F': '11111/10000/10000/11110/10000/10000/10000',
    'G': '01110/10001/10000/10111/10001/10001/01111',
    'H': '10001/10001/10001/11111/10001/10001/10001',
    'I': '01110/00100/00100/00100/00100/00100/01110',
    'J': '00111/00010/00010/00010/00010/10010/01100',
    'K': '10001/10010/10100/11000/10100/10010/10001',
    'L': '10000/10000/10000/10000/10000/10000/11111',
    'M': '10001/11011/10101/10101/10001/10001/10001',
    'N': '10001/11001/10101/10011/10001/10001/10001',
    'O': '01110/10001/10001/10001/10001/10001/01110',
    'P': '11110/10001/10001/11110/10000/10000/10000',
    'Q': '01110/10001/10001/10001/10101/10010/01101',
    'R': '11110/10001/10001/11110/10100/10010/10001',
    'S': '01111/10000/10000/01110/00001/00001/11110',
    'T': '11111/00100/00100/00100/00100/00100/00100',
    'U': '10001/10001/10001/10001/10001/10001/01110',
    'V': '10001/10001/10001/10001/10001/01010/00100',
    'W': '10001/10001/10001/10101/10101/11011/10001',
    'X': '10001/10001/01010/00100/01010/10001/10001',
    'Y': '10001/10001/01010/00100/00100/00100/00100',
    'Z': '11111/00001/00010/00100/01000/10000/11111',
    '.': '00000/00000/00000/00000/00000/00110/00110',
    ',': '00000/00000/00000/00000/00110/00110/00100',
    '!': '00100/00100/00100/00100/00100/00000/00100',
    '?': '01110/10001/00001/00010/00100/00000/00100',
    '-': '00000/00000/00000/11111/00000/00000/00000',
    '+': '00000/00100/00100/11111/00100/00100/00000',
    ':': '00000/00110/00110/00000/00110/00110/00000',
    '/': '00001/00010/00010/00100/01000/01000/10000',
  };

  function canvasGlyphFor(ch) {
    const key = ch.toUpperCase();
    if (CANVAS_GLYPHS[key]) return CANVAS_GLYPHS[key];
    return '11111/10001/10001/10001/10001/10001/11111';
  }

  CanvasRenderingContext2D.prototype.measureText = function (text) {
    const size = parseCanvasFontSize(this._state.font);
    const value = String(text === undefined ? '' : text);
    const width = value.length * size * 0.6;
    return {
      width: width,
      actualBoundingBoxAscent: size * 0.8,
      actualBoundingBoxDescent: size * 0.2,
      actualBoundingBoxLeft: 0,
      actualBoundingBoxRight: width,
      fontBoundingBoxAscent: size * 0.8,
      fontBoundingBoxDescent: size * 0.2,
      alphabeticBaseline: 0,
      hangingBaseline: size * 0.8,
      ideographicBaseline: size * 0.2,
    };
  };

  function drawCanvasText(ctx, text, x, y, stroke) {
    const value = String(text === undefined ? '' : text);
    if (value.length === 0) return;
    const state = ctx._state;
    const fontSize = parseCanvasFontSize(state.font);
    const m = state.transform;
    const origin = canvasMatrixApply(m, Number(x) || 0, Number(y) || 0);
    const scale = Math.sqrt(Math.abs(m[0] * m[3] - m[1] * m[2])) || 1;
    const size = fontSize * scale;
    const unit = Math.max(1, size / 7);
    const advance = unit * 6;
    const totalWidth = value.length * advance;
    let startX = origin[0];
    if (state.textAlign === 'center') startX -= totalWidth / 2;
    else if (state.textAlign === 'right' || state.textAlign === 'end') startX -= totalWidth;
    let baseY = origin[1];
    if (state.textBaseline === 'top' || state.textBaseline === 'hanging') baseY += size * 0.1;
    else if (state.textBaseline === 'middle') baseY -= size * 0.5;
    else if (state.textBaseline === 'bottom' || state.textBaseline === 'ideographic') baseY -= size;
    else baseY -= size * 0.8;
    const paint = stroke ? state.strokePaint : state.fillPaint;
    const alpha = state.globalAlpha;
    for (let i = 0; i < value.length; i++) {
      const glyph = canvasGlyphFor(value.charAt(i));
      const rows = glyph.split('/');
      const gx = Math.floor(startX + i * advance);
      for (let row = 0; row < rows.length; row++) {
        const rowBits = rows[row];
        for (let col = 0; col < rowBits.length; col++) {
          const bit = rowBits.charAt(col) === '1';
          if (!bit) {
            if (!stroke) continue;
            let neighbor = false;
            for (let dr = -1; dr <= 1 && !neighbor; dr++) {
              for (let dc = -1; dc <= 1 && !neighbor; dc++) {
                if (dr === 0 && dc === 0) continue;
                const rr = row + dr, cc = col + dc;
                if (rr >= 0 && rr < rows.length && cc >= 0 && cc < rowBits.length &&
                    rows[rr].charAt(cc) === '1') neighbor = true;
              }
            }
            if (!neighbor) continue;
          }
          const px0 = Math.floor(gx + col * unit);
          const py0 = Math.floor(baseY + row * unit);
          const px1 = Math.max(px0 + 1, Math.ceil(gx + (col + 1) * unit));
          const py1 = Math.max(py0 + 1, Math.ceil(baseY + (row + 1) * unit));
          ctx._fillDeviceRect(px0, py0, px1, py1, paint, alpha);
        }
      }
    }
    markCanvasDirty(ctx.canvas);
  }

  CanvasRenderingContext2D.prototype.fillText = function (text, x, y) {
    drawCanvasText(this, text, x, y, false);
  };
  CanvasRenderingContext2D.prototype.strokeText = function (text, x, y) {
    drawCanvasText(this, text, x, y, true);
  };

  CanvasRenderingContext2D.prototype.createImageData = function (w, h) {
    if (w && typeof w === 'object' && typeof w.width === 'number') {
      return new ImageData(w.width, w.height);
    }
    return new ImageData(Number(w) || 0, Number(h) || 0);
  };
  CanvasRenderingContext2D.prototype.getImageData = function (x, y, w, h) {
    const sx = Math.floor(Number(x) || 0);
    const sy = Math.floor(Number(y) || 0);
    const sw = Math.max(0, Math.floor(Number(w) || 0));
    const sh = Math.max(0, Math.floor(Number(h) || 0));
    const out = new ImageData(sw, sh);
    const dst = out.data;
    for (let row = 0; row < sh; row++) {
      const srcY = sy + row;
      if (srcY < 0 || srcY >= this._height) continue;
      for (let col = 0; col < sw; col++) {
        const srcX = sx + col;
        if (srcX < 0 || srcX >= this._width) continue;
        const si = (srcY * this._width + srcX) * 4;
        const di = (row * sw + col) * 4;
        dst[di] = this._pixels[si];
        dst[di + 1] = this._pixels[si + 1];
        dst[di + 2] = this._pixels[si + 2];
        dst[di + 3] = this._pixels[si + 3];
      }
    }
    return out;
  };
  CanvasRenderingContext2D.prototype.putImageData = function (imageData, dx, dy) {
    if (!imageData || !imageData.data) throw new TypeError('putImageData requires ImageData');
    const ox = Math.floor(Number(dx) || 0);
    const oy = Math.floor(Number(dy) || 0);
    const w = Math.floor(Number(imageData.width) || 0);
    const h = Math.floor(Number(imageData.height) || 0);
    const data = imageData.data;
    for (let row = 0; row < h; row++) {
      const ty = oy + row;
      if (ty < 0 || ty >= this._height) continue;
      for (let col = 0; col < w; col++) {
        const tx = ox + col;
        if (tx < 0 || tx >= this._width) continue;
        const si = (row * w + col) * 4;
        const di = (ty * this._width + tx) * 4;
        this._pixels[di] = data[si];
        this._pixels[di + 1] = data[si + 1];
        this._pixels[di + 2] = data[si + 2];
        this._pixels[di + 3] = data[si + 3];
      }
    }
    markCanvasDirty(this.canvas);
  };

  windowObj.__browser_flush_canvases = function () {
    flushDirtyCanvases();
  };

  function Path2D(init) {
    if (!(this instanceof Path2D)) {
      throw new TypeError("Failed to construct 'Path2D': Please use the 'new' operator.");
    }
    defineHidden(this, '_subpaths', [], true);
    defineHidden(this, '_current', null, true);
    if (typeof init === 'string') parsePath2DData(this, init);
    else if (init && init._subpaths) this.addPath(init);
  }
  Path2D.prototype.moveTo = function (x, y) {
    const sub = { points: [[Number(x) || 0, Number(y) || 0]], closed: false };
    this._subpaths.push(sub);
    this._current = sub;
  };
  Path2D.prototype.lineTo = function (x, y) {
    if (!this._current) {
      this.moveTo(x, y);
      return;
    }
    this._current.points.push([Number(x) || 0, Number(y) || 0]);
  };
  Path2D.prototype.closePath = function () {
    if (this._current) this._current.closed = true;
  };
  Path2D.prototype.rect = function (x, y, w, h) {
    const x0 = Number(x) || 0, y0 = Number(y) || 0, ww = Number(w) || 0, hh = Number(h) || 0;
    const sub = {
      points: [[x0, y0], [x0 + ww, y0], [x0 + ww, y0 + hh], [x0, y0 + hh]],
      closed: true,
    };
    this._subpaths.push(sub);
    this._current = sub;
  };
  Path2D.prototype.roundRect = function (x, y, w, h, radii) {
    const x0 = Number(x) || 0, y0 = Number(y) || 0, ww = Number(w) || 0, hh = Number(h) || 0;
    let r = Array.isArray(radii) ? Number(radii[0]) || 0 : Number(radii) || 0;
    r = Math.max(0, Math.min(Math.abs(ww) / 2, Math.abs(hh) / 2, r));
    if (r <= 0) {
      this.rect(x0, y0, ww, hh);
      return;
    }
    const sub = { points: [], closed: true };
    const corners = [
      [x0 + ww - r, y0 + r, -Math.PI / 2, 0],
      [x0 + ww - r, y0 + hh - r, 0, Math.PI / 2],
      [x0 + r, y0 + hh - r, Math.PI / 2, Math.PI],
      [x0 + r, y0 + r, Math.PI, Math.PI * 1.5],
    ];
    for (let c = 0; c < corners.length; c++) {
      const corner = corners[c];
      for (let i = 0; i <= 6; i++) {
        const a = corner[2] + (corner[3] - corner[2]) * (i / 6);
        sub.points.push([corner[0] + Math.cos(a) * r, corner[1] + Math.sin(a) * r]);
      }
    }
    this._subpaths.push(sub);
    this._current = sub;
  };
  Path2D.prototype.arc = function (cx, cy, r, start, end, ccw) {
    const x = Number(cx) || 0, y = Number(cy) || 0, radius = Math.max(0, Number(r) || 0);
    let a0 = Number(start) || 0, a1 = Number(end) || 0;
    const anticlockwise = !!ccw;
    let sweep = a1 - a0;
    if (!anticlockwise && sweep < 0) sweep += Math.PI * 2;
    if (anticlockwise && sweep > 0) sweep -= Math.PI * 2;
    if (sweep === 0) sweep = Math.PI * 2;
    const steps = Math.max(8, Math.ceil(Math.abs(sweep) / (Math.PI / 12)));
    if (!this._current) this.moveTo(x + Math.cos(a0) * radius, y + Math.sin(a0) * radius);
    for (let i = 1; i <= steps; i++) {
      const a = a0 + sweep * (i / steps);
      this.lineTo(x + Math.cos(a) * radius, y + Math.sin(a) * radius);
    }
  };
  Path2D.prototype.ellipse = function (cx, cy, rx, ry, rotation, start, end, ccw) {
    const x = Number(cx) || 0, y = Number(cy) || 0;
    const rx0 = Number(rx) || 0, ry0 = Number(ry) || 0, rot = Number(rotation) || 0;
    let a0 = Number(start) || 0, a1 = Number(end) || 0;
    const anticlockwise = !!ccw;
    let sweep = a1 - a0;
    if (!anticlockwise && sweep < 0) sweep += Math.PI * 2;
    if (anticlockwise && sweep > 0) sweep -= Math.PI * 2;
    if (sweep === 0) sweep = Math.PI * 2;
    const steps = Math.max(8, Math.ceil(Math.abs(sweep) / (Math.PI / 12)));
    const cosR = Math.cos(rot), sinR = Math.sin(rot);
    if (!this._current) {
      this.moveTo(x + Math.cos(a0) * rx0 * cosR - Math.sin(a0) * ry0 * sinR,
        y + Math.cos(a0) * rx0 * sinR + Math.sin(a0) * ry0 * cosR);
    }
    for (let i = 1; i <= steps; i++) {
      const a = a0 + sweep * (i / steps);
      const px = Math.cos(a) * rx0, py = Math.sin(a) * ry0;
      this.lineTo(x + px * cosR - py * sinR, y + px * sinR + py * cosR);
    }
  };
  Path2D.prototype.arcTo = function (x1, y1, x2, y2) {
    this.lineTo(Number(x1) || 0, Number(y1) || 0);
    this.lineTo(Number(x2) || 0, Number(y2) || 0);
  };
  Path2D.prototype.quadraticCurveTo = function (cpx, cpy, x, y) {
    const cur = this._current && this._current.points.length
      ? this._current.points[this._current.points.length - 1]
      : [0, 0];
    const p0x = cur[0], p0y = cur[1];
    const c1x = Number(cpx) || 0, c1y = Number(cpy) || 0;
    const p1x = Number(x) || 0, p1y = Number(y) || 0;
    for (let i = 1; i <= 16; i++) {
      const t = i / 16, u = 1 - t;
      this.lineTo(u * u * p0x + 2 * u * t * c1x + t * t * p1x,
        u * u * p0y + 2 * u * t * c1y + t * t * p1y);
    }
  };
  Path2D.prototype.bezierCurveTo = function (cp1x, cp1y, cp2x, cp2y, x, y) {
    const cur = this._current && this._current.points.length
      ? this._current.points[this._current.points.length - 1]
      : [0, 0];
    const p0x = cur[0], p0y = cur[1];
    const c1x = Number(cp1x) || 0, c1y = Number(cp1y) || 0;
    const c2x = Number(cp2x) || 0, c2y = Number(cp2y) || 0;
    const p1x = Number(x) || 0, p1y = Number(y) || 0;
    for (let i = 1; i <= 16; i++) {
      const t = i / 16, u = 1 - t;
      const b0 = u * u * u, b1 = 3 * u * u * t, b2 = 3 * u * t * t, b3 = t * t * t;
      this.lineTo(b0 * p0x + b1 * c1x + b2 * c2x + b3 * p1x,
        b0 * p0y + b1 * c1y + b2 * c2y + b3 * p1y);
    }
  };
  Path2D.prototype.addPath = function (path, transform) {
    if (!path || !path._subpaths) return;
    const m = transform && typeof transform === 'object'
      ? [Number(transform.a ?? transform.m11 ?? 1) || 0, Number(transform.b ?? transform.m12 ?? 0) || 0,
         Number(transform.c ?? transform.m21 ?? 0) || 0, Number(transform.d ?? transform.m22 ?? 1) || 0,
         Number(transform.e ?? transform.m41 ?? 0) || 0, Number(transform.f ?? transform.m42 ?? 0) || 0]
      : null;
    for (let i = 0; i < path._subpaths.length; i++) {
      const src = path._subpaths[i];
      const pts = [];
      for (let j = 0; j < src.points.length; j++) {
        const p = src.points[j];
        pts.push(m ? [m[0] * p[0] + m[2] * p[1] + m[4], m[1] * p[0] + m[3] * p[1] + m[5]] : [p[0], p[1]]);
      }
      const sub = { points: pts, closed: src.closed };
      this._subpaths.push(sub);
      this._current = sub;
    }
  };

  function parsePath2DData(path, data) {
    const tokens = String(data).match(/[a-zA-Z]|[-+]?(?:\d*\.\d+|\d+\.?)(?:[eE][-+]?\d+)?/g) || [];
    let i = 0;
    let cmd = '';
    let cx = 0, cy = 0, sx = 0, sy = 0;
    const num = function () {
      const value = Number(tokens[i]);
      i++;
      return isFinite(value) ? value : 0;
    };
    while (i < tokens.length) {
      if (/^[a-zA-Z]$/.test(tokens[i])) {
        cmd = tokens[i];
        i++;
      } else if (!cmd) {
        break;
      }
      const relative = cmd === cmd.toLowerCase();
      const upper = cmd.toUpperCase();
      if (upper === 'M') {
        let x = num(), y = num();
        if (relative) { x += cx; y += cy; }
        path.moveTo(x, y);
        cx = x; cy = y; sx = x; sy = y;
        cmd = relative ? 'l' : 'L';
      } else if (upper === 'L') {
        let x = num(), y = num();
        if (relative) { x += cx; y += cy; }
        path.lineTo(x, y);
        cx = x; cy = y;
      } else if (upper === 'H') {
        let x = num();
        if (relative) x += cx;
        path.lineTo(x, cy);
        cx = x;
      } else if (upper === 'V') {
        let y = num();
        if (relative) y += cy;
        path.lineTo(cx, y);
        cy = y;
      } else if (upper === 'C') {
        let x1 = num(), y1 = num(), x2 = num(), y2 = num(), x = num(), y = num();
        if (relative) { x1 += cx; y1 += cy; x2 += cx; y2 += cy; x += cx; y += cy; }
        path.bezierCurveTo(x1, y1, x2, y2, x, y);
        cx = x; cy = y;
      } else if (upper === 'Q') {
        let x1 = num(), y1 = num(), x = num(), y = num();
        if (relative) { x1 += cx; y1 += cy; x += cx; y += cy; }
        path.quadraticCurveTo(x1, y1, x, y);
        cx = x; cy = y;
      } else if (upper === 'A') {
        num(); num(); num(); num(); num();
        let x = num(), y = num();
        if (relative) { x += cx; y += cy; }
        path.lineTo(x, y);
        cx = x; cy = y;
      } else if (upper === 'Z') {
        path.closePath();
        cx = sx; cy = sy;
        cmd = '';
      } else {
        if (i < tokens.length && !/^[a-zA-Z]$/.test(tokens[i])) i++;
        else cmd = '';
      }
    }
  }
  windowObj.Path2D = Path2D;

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
    createHTMLDocument: function (title) {
      let docId = -1;
      if (typeof __native.createHtmlDocument === 'function') {
        docId = Number(__native.createHtmlDocument(title === undefined ? '' : String(title)));
      }
      if (docId < 0 && typeof __native.createDocument === 'function') {
        docId = Number(__native.createDocument());
        if (docId >= 0) {
          const doc = wrapNode(docId);
          doc.__contentType = 'text/html';
          const html = doc.createElement('html');
          const head = doc.createElement('head');
          const body = doc.createElement('body');
          doc.appendChild(html);
          html.appendChild(head);
          html.appendChild(body);
          if (title !== undefined && title !== null && String(title) !== '') {
            const titleEl = doc.createElement('title');
            titleEl.textContent = String(title);
            head.appendChild(titleEl);
          }
        }
      }
      if (docId < 0) {
        throw new DOMException('createHTMLDocument is not supported', 'NotSupportedError');
      }
      const doc = wrapNode(docId);
      doc.__contentType = 'text/html';
      return doc;
    },
    createDocument: function (namespace, qualifiedName, _doctype) {
      if (typeof __native.createDocument !== 'function') {
        throw new DOMException('createDocument is not supported', 'NotSupportedError');
      }
      const docId = Number(__native.createDocument());
      if (docId < 0) throw new DOMException('createDocument failed', 'NotSupportedError');
      const doc = wrapNode(docId);
      const qname = qualifiedName === undefined || qualifiedName === null ? '' : String(qualifiedName);
      if (qname !== '') {
        const ns = namespace === undefined || namespace === null ? '' : String(namespace);
        const root = doc.createElementNS(ns, qname);
        doc.appendChild(root);
      }
      return doc;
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
  function nativePageSelectionText() {
    if (typeof __native.selectionText !== 'function') return '';
    try {
      return String(__native.selectionText() || '');
    } catch (_e) {
      return '';
    }
  }
  function clearNativePageSelection() {
    const hadPageText = nativePageSelectionText() !== '';
    if (typeof __native.clearSelection !== 'function') return hadPageText;
    try {
      const changed = __native.clearSelection();
      return !!changed || hadPageText;
    } catch (_e) {
      return hadPageText;
    }
  }
  let lastSelectionText = '';
  function notifySelectionChanged(force) {
    const current = selectionSingleton ? selectionSingleton.toString() : '';
    if (!force && current === lastSelectionText) return;
    lastSelectionText = current;
    try {
      const event = new Event('selectionchange', { bubbles: true, cancelable: false });
      event.isTrusted = true;
      dispatchEventObject(DOCUMENT_TARGET, event, true);
    } catch (_e) {
      // ignore listener failures
    }
  }
  Object.defineProperties(Selection.prototype, {
    rangeCount: { configurable: true, enumerable: true, get: function () { return this._ranges.length; } },
    isCollapsed: {
      configurable: true, enumerable: true,
      get: function () {
        if (nativePageSelectionText()) return false;
        return this._ranges.length === 0 || this._ranges[0].collapsed;
      },
    },
    anchorNode: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].startContainer : null; } },
    anchorOffset: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].startOffset : 0; } },
    focusNode: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].endContainer : null; } },
    focusOffset: { configurable: true, enumerable: true, get: function () { return this._ranges.length ? this._ranges[0].endOffset : 0; } },
    type: {
      configurable: true, enumerable: true,
      get: function () {
        if (nativePageSelectionText()) return 'Range';
        return this._ranges.length ? 'Range' : 'None';
      },
    },
  });
  Selection.prototype.getRangeAt = function (index) {
    const i = Number(index) | 0;
    if (i < 0 || i >= this._ranges.length) throw new DOMException('Index out of range.', 'IndexSizeError');
    return this._ranges[i];
  };
  Selection.prototype.addRange = function (range) {
    if (!range || !(range instanceof Range)) throw new TypeError('Selection.addRange requires a Range');
    const hadPage = clearNativePageSelection();
    if (this._ranges.length === 0) this._ranges.push(range);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.removeRange = function (range) {
    const hadPage = clearNativePageSelection();
    const i = this._ranges.indexOf(range);
    if (i >= 0) this._ranges.splice(i, 1);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.removeAllRanges = function () {
    const hadPage = clearNativePageSelection();
    this._ranges.length = 0;
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.empty = function () {
    const hadPage = clearNativePageSelection();
    this._ranges.length = 0;
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.collapse = function (node, offset) {
    const hadPage = clearNativePageSelection();
    const range = createRangeInternal();
    range.setStart(node, offset);
    range.collapse(true);
    this._ranges.length = 0;
    this._ranges.push(range);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.collapseToStart = function () {
    const hadPage = clearNativePageSelection();
    if (this._ranges.length) this._ranges[0].collapse(true);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.collapseToEnd = function () {
    const hadPage = clearNativePageSelection();
    if (this._ranges.length) this._ranges[0].collapse(false);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.selectAllChildren = function (node) {
    const hadPage = clearNativePageSelection();
    const range = createRangeInternal();
    range.selectNodeContents(node);
    this._ranges.length = 0;
    this._ranges.push(range);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.setBaseAndExtent = function (anchorNode, anchorOffset, focusNode, focusOffset) {
    const hadPage = clearNativePageSelection();
    const range = createRangeInternal();
    range.setStart(anchorNode, anchorOffset);
    range.setEnd(focusNode, focusOffset);
    this._ranges.length = 0;
    this._ranges.push(range);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.extend = function (node, offset) {
    const hadPage = clearNativePageSelection();
    if (!this._ranges.length) this.collapse(node, offset);
    else this._ranges[0].setEnd(node, offset);
    notifySelectionChanged(hadPage);
  };
  Selection.prototype.toString = function () {
    const pageText = nativePageSelectionText();
    if (pageText) return pageText;
    return this._ranges.length ? this._ranges[0].toString() : '';
  };

  const NodeFilter = {
    SHOW_ALL: 0xFFFFFFFF,
    SHOW_ELEMENT: 0x1,
    SHOW_ATTRIBUTE: 0x2,
    SHOW_TEXT: 0x4,
    SHOW_CDATA_SECTION: 0x8,
    SHOW_ENTITY_REFERENCE: 0x10,
    SHOW_ENTITY: 0x20,
    SHOW_PROCESSING_INSTRUCTION: 0x40,
    SHOW_COMMENT: 0x80,
    SHOW_DOCUMENT: 0x100,
    SHOW_DOCUMENT_TYPE: 0x200,
    SHOW_DOCUMENT_FRAGMENT: 0x400,
    SHOW_NOTATION: 0x800,
    FILTER_ACCEPT: 1,
    FILTER_REJECT: 2,
    FILTER_SKIP: 3,
  };

  function NodeIterator() {
    throw new TypeError('Illegal constructor');
  }
  NodeIterator.prototype = Object.create(Object.prototype);
  Object.defineProperty(NodeIterator.prototype, 'constructor', {
    value: NodeIterator, writable: true, enumerable: false, configurable: true,
  });
  function nodeIteratorShowBit(node) {
    const type = node && node.nodeType;
    if (type === 1) return NodeFilter.SHOW_ELEMENT;
    if (type === 3) return NodeFilter.SHOW_TEXT;
    if (type === 8) return NodeFilter.SHOW_COMMENT;
    if (type === 9) return NodeFilter.SHOW_DOCUMENT;
    if (type === 10) return NodeFilter.SHOW_DOCUMENT_TYPE;
    if (type === 11) return NodeFilter.SHOW_DOCUMENT_FRAGMENT;
    return 0;
  }
  function nodeIteratorAccept(iterator, node) {
    if ((iterator._whatToShow & nodeIteratorShowBit(node)) === 0) return NodeFilter.FILTER_SKIP;
    if (!iterator._filter) return NodeFilter.FILTER_ACCEPT;
    let result;
    if (typeof iterator._filter === 'function') {
      result = iterator._filter(node);
    } else if (typeof iterator._filter.acceptNode === 'function') {
      result = iterator._filter.acceptNode(node);
    } else {
      return NodeFilter.FILTER_ACCEPT;
    }
    return Number(result);
  }
  function nodeIteratorNextInOrder(node, root) {
    const child = node.firstChild;
    if (child) return child;
    if (node === root) return null;
    let cur = node;
    while (cur && cur !== root) {
      const next = cur.nextSibling;
      if (next) return next;
      cur = cur.parentNode;
    }
    return null;
  }
  function nodeIteratorPreviousInOrder(node, root) {
    if (node === root) return null;
    const prev = node.previousSibling;
    if (prev) {
      let cur = prev;
      let last = cur.lastChild;
      while (last) {
        cur = last;
        last = cur.lastChild;
      }
      return cur;
    }
    return node.parentNode;
  }
  function createNodeIteratorInternal(root, whatToShow, filter) {
    const iterator = Object.create(NodeIterator.prototype);
    defineHidden(iterator, '_root', root, false);
    defineHidden(iterator, '_referenceNode', root, true);
    defineHidden(iterator, '_pointerBeforeReferenceNode', true, true);
    defineHidden(iterator, '_whatToShow', whatToShow >>> 0, false);
    defineHidden(iterator, '_filter', filter === undefined ? null : filter, false);
    return iterator;
  }
  Object.defineProperties(NodeIterator.prototype, {
    root: { configurable: true, enumerable: true, get: function () { return this._root; } },
    referenceNode: {
      configurable: true, enumerable: true, get: function () { return this._referenceNode; },
    },
    pointerBeforeReferenceNode: {
      configurable: true, enumerable: true,
      get: function () { return this._pointerBeforeReferenceNode; },
    },
    whatToShow: { configurable: true, enumerable: true, get: function () { return this._whatToShow; } },
    filter: { configurable: true, enumerable: true, get: function () { return this._filter; } },
  });
  NodeIterator.prototype.nextNode = function () {
    let candidate = this._pointerBeforeReferenceNode
      ? this._referenceNode
      : nodeIteratorNextInOrder(this._referenceNode, this._root);
    let guard = 0;
    while (candidate && guard++ < 200000) {
      if (nodeIteratorAccept(this, candidate) === NodeFilter.FILTER_ACCEPT) {
        this._referenceNode = candidate;
        this._pointerBeforeReferenceNode = false;
        return candidate;
      }
      candidate = nodeIteratorNextInOrder(candidate, this._root);
    }
    return null;
  };
  NodeIterator.prototype.previousNode = function () {
    let candidate = this._pointerBeforeReferenceNode
      ? nodeIteratorPreviousInOrder(this._referenceNode, this._root)
      : this._referenceNode;
    let guard = 0;
    while (candidate && guard++ < 200000) {
      if (nodeIteratorAccept(this, candidate) === NodeFilter.FILTER_ACCEPT) {
        this._referenceNode = candidate;
        this._pointerBeforeReferenceNode = true;
        return candidate;
      }
      candidate = nodeIteratorPreviousInOrder(candidate, this._root);
    }
    return null;
  };
  NodeIterator.prototype.detach = function () {};

  function TreeWalker() {
    throw new TypeError('Illegal constructor');
  }
  TreeWalker.prototype = Object.create(Object.prototype);
  Object.defineProperty(TreeWalker.prototype, 'constructor', {
    value: TreeWalker, writable: true, enumerable: false, configurable: true,
  });
  function treeWalkerAccept(walker, node) {
    if ((walker._whatToShow & nodeIteratorShowBit(node)) === 0) return NodeFilter.FILTER_SKIP;
    if (!walker._filter) return NodeFilter.FILTER_ACCEPT;
    let result;
    if (typeof walker._filter === 'function') {
      result = walker._filter(node);
    } else if (typeof walker._filter.acceptNode === 'function') {
      result = walker._filter.acceptNode(node);
    } else {
      return NodeFilter.FILTER_ACCEPT;
    }
    const code = Number(result);
    if (code !== NodeFilter.FILTER_ACCEPT && code !== NodeFilter.FILTER_REJECT && code !== NodeFilter.FILTER_SKIP) {
      throw new TypeError("Failed to execute 'TreeWalker': The filter returned an invalid value.");
    }
    return code;
  }
  function treeWalkerNextSkippingChildren(node, root) {
    let cur = node;
    let guard = 0;
    while (cur && cur !== root && guard++ < 200000) {
      const next = cur.nextSibling;
      if (next) return next;
      cur = cur.parentNode;
    }
    return null;
  }
  function treeWalkerLastVisibleInSubtree(walker, node) {
    const result = treeWalkerAccept(walker, node);
    if (result === NodeFilter.FILTER_REJECT) return null;
    let child = node.lastChild;
    while (child) {
      const found = treeWalkerLastVisibleInSubtree(walker, child);
      if (found) return found;
      child = child.previousSibling;
    }
    return result === NodeFilter.FILTER_ACCEPT ? node : null;
  }
  function treeWalkerInRoot(node, root) {
    let cur = node;
    let guard = 0;
    while (cur && guard++ < 200000) {
      if (cur === root) return true;
      cur = cur.parentNode;
    }
    return false;
  }
  function createTreeWalkerInternal(root, whatToShow, filter) {
    const walker = Object.create(TreeWalker.prototype);
    defineHidden(walker, '_root', root, false);
    defineHidden(walker, '_current', root, true);
    defineHidden(walker, '_whatToShow', (whatToShow === undefined || whatToShow === null ? 0xFFFFFFFF : Number(whatToShow)) >>> 0, false);
    defineHidden(walker, '_filter', filter === undefined || filter === null ? null : filter, false);
    return walker;
  }
  Object.defineProperties(TreeWalker.prototype, {
    root: {
      configurable: true, enumerable: true,
      get: function () { return this._root; },
    },
    whatToShow: {
      configurable: true, enumerable: true,
      get: function () { return this._whatToShow; },
    },
    filter: {
      configurable: true, enumerable: true,
      get: function () { return this._filter; },
    },
    currentNode: {
      configurable: true, enumerable: true,
      get: function () { return this._current; },
      set: function (value) {
        if (!value || typeof value.__nodeId !== 'number') {
          throw new TypeError("Failed to set the 'currentNode' property on 'TreeWalker': The provided value is not of type 'Node'.");
        }
        if (!treeWalkerInRoot(value, this._root)) {
          throw new DOMException("Failed to set the 'currentNode' property on 'TreeWalker': The node is not in the root subtree.", 'InvalidStateError');
        }
        this._current = value;
      },
    },
  });
  TreeWalker.prototype.parentNode = function () {
    let node = this._current;
    let guard = 0;
    while (node && node !== this._root && guard++ < 200000) {
      node = node.parentNode;
      if (!node) return null;
      if (treeWalkerAccept(this, node) === NodeFilter.FILTER_ACCEPT) {
        this._current = node;
        return node;
      }
    }
    return null;
  };
  TreeWalker.prototype.nextNode = function () {
    let node = this._current;
    let result = NodeFilter.FILTER_ACCEPT;
    let guard = 0;
    while (guard++ < 200000) {
      let candidate;
      if (node === this._root || result !== NodeFilter.FILTER_REJECT) {
        candidate = nodeIteratorNextInOrder(node, this._root);
      } else {
        candidate = treeWalkerNextSkippingChildren(node, this._root);
      }
      if (!candidate) return null;
      node = candidate;
      result = treeWalkerAccept(this, node);
      if (result === NodeFilter.FILTER_ACCEPT) {
        this._current = node;
        return node;
      }
    }
    return null;
  };
  TreeWalker.prototype.previousNode = function () {
    let node = this._current;
    let guard = 0;
    while (node && node !== this._root && guard++ < 200000) {
      let sibling = node.previousSibling;
      while (sibling) {
        const found = treeWalkerLastVisibleInSubtree(this, sibling);
        if (found) {
          this._current = found;
          return found;
        }
        sibling = sibling.previousSibling;
      }
      node = node.parentNode;
      if (!node) return null;
      if (treeWalkerAccept(this, node) === NodeFilter.FILTER_ACCEPT) {
        this._current = node;
        return node;
      }
    }
    return null;
  };
  TreeWalker.prototype.firstChild = function () {
    let node = this._current.firstChild;
    let guard = 0;
    while (node && guard++ < 200000) {
      const result = treeWalkerAccept(this, node);
      if (result === NodeFilter.FILTER_ACCEPT) {
        this._current = node;
        return node;
      }
      if (result === NodeFilter.FILTER_SKIP && node.firstChild) {
        node = node.firstChild;
        continue;
      }
      if (node.firstChild && result !== NodeFilter.FILTER_REJECT) {
        node = node.firstChild;
        continue;
      }
      while (node && node !== this._current && !node.nextSibling) node = node.parentNode;
      if (!node || node === this._current) return null;
      node = node.nextSibling;
    }
    return null;
  };
  TreeWalker.prototype.lastChild = function () {
    let node = this._current.lastChild;
    let guard = 0;
    while (node && guard++ < 200000) {
      const result = treeWalkerAccept(this, node);
      if (result === NodeFilter.FILTER_ACCEPT) {
        this._current = node;
        return node;
      }
      if (node.lastChild && result !== NodeFilter.FILTER_REJECT) {
        node = node.lastChild;
        continue;
      }
      while (node && node !== this._current && !node.previousSibling) node = node.parentNode;
      if (!node || node === this._current) return null;
      node = node.previousSibling;
    }
    return null;
  };
  TreeWalker.prototype.previousSibling = function () {
    let node = this._current;
    let guard = 0;
    while (node && node !== this._root && guard++ < 200000) {
      let sib = node.previousSibling;
      while (sib) {
        const result = treeWalkerAccept(this, sib);
        if (result === NodeFilter.FILTER_ACCEPT) {
          this._current = sib;
          return sib;
        }
        if (result === NodeFilter.FILTER_REJECT) {
          sib = sib.previousSibling;
          continue;
        }
        let last = sib.lastChild;
        let sub = 0;
        while (last && sub++ < 200000) {
          const subResult = treeWalkerAccept(this, last);
          if (subResult === NodeFilter.FILTER_ACCEPT) {
            this._current = last;
            return last;
          }
          if (subResult === NodeFilter.FILTER_SKIP) {
            last = last.lastChild || (last === sib ? null : last.previousSibling);
          } else {
            last = last === sib ? null : last.previousSibling;
          }
        }
        sib = sib.previousSibling;
      }
      node = node.parentNode;
      if (!node || node === this._root) return null;
      if (treeWalkerAccept(this, node) === NodeFilter.FILTER_ACCEPT) return null;
    }
    return null;
  };
  TreeWalker.prototype.nextSibling = function () {
    let node = this._current;
    let guard = 0;
    while (node && node !== this._root && guard++ < 200000) {
      let sib = node.nextSibling;
      while (sib) {
        const result = treeWalkerAccept(this, sib);
        if (result === NodeFilter.FILTER_ACCEPT) {
          this._current = sib;
          return sib;
        }
        if (result === NodeFilter.FILTER_REJECT) {
          sib = sib.nextSibling;
          continue;
        }
        let first = sib.firstChild;
        let sub = 0;
        while (first && sub++ < 200000) {
          const subResult = treeWalkerAccept(this, first);
          if (subResult === NodeFilter.FILTER_ACCEPT) {
            this._current = first;
            return first;
          }
          if (subResult === NodeFilter.FILTER_SKIP) {
            first = first.firstChild || (first === sib ? null : first.nextSibling);
          } else {
            first = first === sib ? null : first.nextSibling;
          }
        }
        sib = sib.nextSibling;
      }
      node = node.parentNode;
      if (!node || node === this._root) return null;
      if (treeWalkerAccept(this, node) === NodeFilter.FILTER_ACCEPT) return null;
    }
    return null;
  };

  function documentQuerySelectorIn(rootId, selector) {
    if (typeof __native.querySelectorIn === 'function') {
      const found = Number(__native.querySelectorIn(rootId, selector));
      return found >= 0 ? found : -1;
    }
    if (rootId === DOCUMENT_TARGET) return Number(__native.querySelector(selector));
    return -1;
  }

  function documentQuerySelectorAllIn(rootId, selector) {
    if (typeof __native.querySelectorAllIn === 'function') {
      return __native.querySelectorAllIn(rootId, selector);
    }
    if (rootId === DOCUMENT_TARGET) return __native.querySelectorAll(selector);
    return [];
  }

  function setDocumentTitleElement(doc, value) {
    const rootId = nodeIdOf(doc);
    const titleId = documentQuerySelectorIn(rootId, 'title');
    if (titleId >= 0) {
      wrapNode(titleId).textContent = value;
      return;
    }
    let headId = documentQuerySelectorIn(rootId, 'head');
    if (headId < 0) {
      const htmlId = documentQuerySelectorIn(rootId, 'html');
      if (htmlId >= 0) {
        const head = doc.createElement('head');
        wrapNode(htmlId).appendChild(head);
        headId = nodeIdOf(head);
      }
    }
    if (headId >= 0) {
      const title = doc.createElement('title');
      title.textContent = value;
      wrapNode(headId).appendChild(title);
    }
  }

  const adoptedStyleSheetStore = new Map();

  function getAdoptedStyleSheets(scopeId) {
    const list = adoptedStyleSheetStore.get(scopeId);
    return list ? list.slice() : [];
  }

  function syncAdoptedStyleSheets(scopeId) {
    if (typeof __native.setAdoptedStyleSheets !== 'function') return;
    const list = adoptedStyleSheetStore.get(scopeId) || [];
    const css = [];
    for (let i = 0; i < list.length; i++) {
      const sheet = list[i];
      if (sheet && !sheet._disabled) css.push(sheet._cssText);
    }
    try {
      __native.setAdoptedStyleSheets(scopeId, css);
    } catch (_e) {
      // ignore host update failures
    }
  }

  function setAdoptedStyleSheetsForScope(scopeId, value) {
    if (value === null || value === undefined || typeof value[Symbol.iterator] !== 'function') {
      throw new TypeError("Failed to set 'adoptedStyleSheets': The provided value is not iterable.");
    }
    const list = Array.from(value);
    for (let i = 0; i < list.length; i++) {
      if (!(list[i] instanceof CSSStyleSheet)) {
        throw new TypeError("Failed to set 'adoptedStyleSheets': The provided value is not a CSSStyleSheet.");
      }
    }
    const previous = adoptedStyleSheetStore.get(scopeId) || [];
    for (let i = 0; i < previous.length; i++) {
      if (previous[i] && previous[i]._adoptedScopes) previous[i]._adoptedScopes.delete(scopeId);
    }
    adoptedStyleSheetStore.set(scopeId, list);
    for (let i = 0; i < list.length; i++) {
      if (list[i]._adoptedScopes) list[i]._adoptedScopes.add(scopeId);
    }
    syncAdoptedStyleSheets(scopeId);
  }

  function splitCssRuleTexts(text) {
    const out = [];
    let start = 0;
    let depth = 0;
    let quote = '';
    let comment = false;
    let escaped = false;
    for (let i = 0; i < text.length; i++) {
      const ch = text[i];
      const next = text[i + 1];
      if (comment) {
        if (ch === '*' && next === '/') {
          comment = false;
          i++;
        }
        continue;
      }
      if (quote) {
        if (escaped) {
          escaped = false;
        } else if (ch === '\\') {
          escaped = true;
        } else if (ch === quote) {
          quote = '';
        }
        continue;
      }
      if (ch === '/' && next === '*') {
        comment = true;
        i++;
        continue;
      }
      if (ch === '"' || ch === "'") {
        quote = ch;
        continue;
      }
      if (ch === '{') {
        depth++;
        continue;
      }
      if (ch === '}') {
        if (depth > 0) depth--;
        if (depth === 0) {
          const rule = text.slice(start, i + 1).trim();
          if (rule) out.push(rule);
          start = i + 1;
        }
        continue;
      }
      if (ch === ';' && depth === 0) {
        const rule = text.slice(start, i + 1).trim();
        if (rule) out.push(rule);
        start = i + 1;
      }
    }
    const tail = text.slice(start).trim();
    if (tail) out.push(tail);
    return out;
  }

  function collectDocumentStyleSheets(doc) {
    const out = [];
    const rootId = nodeIdOf(doc);
    let ids = [];
    if (typeof __native.querySelectorAllIn === 'function') {
      ids = __native.querySelectorAllIn(rootId, 'style, link[rel~="stylesheet"]');
    }
    for (let i = 0; i < ids.length; i++) {
      const id = ids[i];
      const tag = String(__native.tagName(id) || '').toLowerCase();
      const sheet = new CSSStyleSheet();
      sheet._ownerNode = wrapNode(id);
      if (tag === 'style') {
        sheet._cssText = attrOrNull(__native.textContent(id)) || '';
      } else {
        const raw = attrOrNull(__native.getAttribute(id, 'href'));
        if (raw !== null && raw !== '') {
          try {
            defineHidden(sheet, '_href', new URL(raw, doc.baseURI).href, true);
          } catch (_e) {
            defineHidden(sheet, '_href', raw, true);
          }
        }
      }
      out.push(sheet);
    }
    return out;
  }

  function CSSStyleSheet() {
    if (!(this instanceof CSSStyleSheet)) {
      throw new TypeError("Failed to construct 'CSSStyleSheet': Please use the 'new' operator.");
    }
    defineHidden(this, '_cssText', '', true);
    defineHidden(this, '_rules', null, true);
    defineHidden(this, '_adoptedScopes', new Set(), true);
    defineHidden(this, '_disabled', false, true);
    defineHidden(this, '_ownerNode', null, true);
  }
  CSSStyleSheet.prototype = Object.create(Object.prototype);
  Object.defineProperty(CSSStyleSheet.prototype, 'constructor', {
    value: CSSStyleSheet, writable: true, enumerable: false, configurable: true,
  });
  CSSStyleSheet.prototype._getRules = function () {
    if (this._rules === null) {
      const parts = splitCssRuleTexts(this._cssText);
      this._rules = parts.map(function (cssText) {
        return { cssText: cssText, type: 1, parentStyleSheet: null };
      });
    }
    return this._rules;
  };
  CSSStyleSheet.prototype._sync = function () {
    const scopes = this._adoptedScopes;
    if (!scopes) return;
    const list = Array.from(scopes);
    for (let i = 0; i < list.length; i++) syncAdoptedStyleSheets(list[i]);
  };
  CSSStyleSheet.prototype.replaceSync = function (text) {
    this._cssText = text === undefined || text === null ? '' : String(text);
    this._rules = null;
    this._sync();
  };
  CSSStyleSheet.prototype.replace = function (text) {
    this.replaceSync(text);
    return Promise.resolve(this);
  };
  CSSStyleSheet.prototype.insertRule = function (rule, index) {
    const rules = this._getRules();
    let idx = index === undefined ? 0 : Number(index);
    if (!isFinite(idx)) idx = 0;
    idx = Math.floor(idx);
    if (idx < 0 || idx > rules.length) {
      throw new DOMException("Failed to execute 'insertRule' on 'CSSStyleSheet': The index provided (" + String(index) + ') is larger than the maximum allowed index (' + rules.length + ').', 'IndexSizeError');
    }
    rules.splice(idx, 0, { cssText: String(rule), type: 1, parentStyleSheet: null });
    this._cssText = rules.map(function (entry) { return entry.cssText; }).join('\n');
    this._sync();
    return idx;
  };
  CSSStyleSheet.prototype.deleteRule = function (index) {
    const rules = this._getRules();
    const idx = Math.floor(Number(index));
    if (!isFinite(idx) || idx < 0 || idx >= rules.length) {
      throw new DOMException("Failed to execute 'deleteRule' on 'CSSStyleSheet': The index provided (" + String(index) + ') is larger than the maximum allowed index (' + rules.length + ').', 'IndexSizeError');
    }
    rules.splice(idx, 1);
    this._cssText = rules.map(function (entry) { return entry.cssText; }).join('\n');
    this._sync();
  };
  Object.defineProperties(CSSStyleSheet.prototype, {
    cssRules: {
      configurable: true, enumerable: true,
      get: function () {
        const rules = this._getRules().slice();
        for (let i = 0; i < rules.length; i++) rules[i].parentStyleSheet = this;
        Object.defineProperty(rules, 'item', {
          configurable: true, enumerable: false,
          value: function (i) { return this[Number(i)] || null; },
        });
        return rules;
      },
    },
    rules: {
      configurable: true, enumerable: true,
      get: function () { return this.cssRules; },
    },
    disabled: {
      configurable: true, enumerable: true,
      get: function () { return this._disabled === true; },
      set: function (value) {
        const next = !!value;
        if (this._disabled === next) return;
        this._disabled = next;
        this._sync();
      },
    },
    ownerNode: {
      configurable: true, enumerable: true,
      get: function () { return this._ownerNode; },
    },
    href: {
      configurable: true, enumerable: true,
      get: function () { return this._href === undefined ? null : this._href; },
    },
    type: {
      configurable: true, enumerable: true,
      get: function () { return 'text/css'; },
    },
  });

  const documentMethods = {
    createNodeIterator(root, whatToShow, filter, _entityReferenceExpansion) {
      if (!root || typeof root !== 'object' || typeof root.__nodeId !== 'number') {
        throw new TypeError("Failed to execute 'createNodeIterator' on 'Document': parameter 1 is not of type 'Node'.");
      }
      const show = whatToShow === undefined || whatToShow === null ? 0xFFFFFFFF : Number(whatToShow);
      return createNodeIteratorInternal(root, show, filter);
    },
    createTreeWalker(root, whatToShow, filter, _entityReferenceExpansion) {
      if (!root || typeof root !== 'object' || typeof root.__nodeId !== 'number') {
        throw new TypeError("Failed to execute 'createTreeWalker' on 'Document': parameter 1 is not of type 'Node'.");
      }
      return createTreeWalkerInternal(root, whatToShow, filter);
    },
    createRange() {
      return createRangeInternal();
    },
    getSelection() {
      return getSelectionInternal();
    },
    getElementById(id) {
      if (id === undefined || id === null) return null;
      const rootId = nodeIdOf(this);
      let found = -1;
      if (typeof __native.getElementByIdIn === 'function') {
        found = Number(__native.getElementByIdIn(rootId, String(id)));
      } else if (rootId === DOCUMENT_TARGET) {
        found = Number(__native.getElementById(String(id)));
      }
      return found >= 0 ? wrapNode(found) : null;
    },
    querySelector(selector) {
      if (selector === undefined || selector === null) return null;
      const found = documentQuerySelectorIn(nodeIdOf(this), String(selector));
      return found >= 0 ? wrapNode(found) : null;
    },
    querySelectorAll(selector) {
      if (selector === undefined || selector === null) return makeNodeList([]);
      return makeNodeList(documentQuerySelectorAllIn(nodeIdOf(this), String(selector)).map(wrapNode));
    },
    getElementsByClassName(cls) {
      if (cls === undefined || cls === null) return makeHTMLCollection([]);
      const rootId = nodeIdOf(this);
      if (typeof __native.getElementsByClassNameIn === 'function') {
        return makeHTMLCollection(__native.getElementsByClassNameIn(rootId, String(cls)).map(wrapNode));
      }
      if (rootId === DOCUMENT_TARGET) {
        return makeHTMLCollection(__native.getElementsByClassName(String(cls)).map(wrapNode));
      }
      return makeHTMLCollection([]);
    },
    getElementsByTagName(tag) {
      if (tag === undefined || tag === null) return makeHTMLCollection([]);
      const rootId = nodeIdOf(this);
      if (typeof __native.getElementsByTagNameIn === 'function') {
        return makeHTMLCollection(__native.getElementsByTagNameIn(rootId, String(tag)).map(wrapNode));
      }
      if (rootId === DOCUMENT_TARGET) {
        return makeHTMLCollection(__native.getElementsByTagName(String(tag)).map(wrapNode));
      }
      return makeHTMLCollection([]);
    },
    getElementsByName(name) {
      if (name === undefined || name === null) return makeNodeList([]);
      const want = String(name);
      const out = makeNodeList(this.querySelectorAll('[name]').filter(function (el) {
        return el.getAttribute('name') === want;
      }));
      Object.defineProperty(out, 'namedItem', {
        configurable: true, enumerable: false,
        value: function (value) { return this.find(function (el) { return el.getAttribute('name') === String(value); }) || null; },
      });
      return out;
    },
    createElement(tag) {
      const owner = nodeIdOf(this);
      const name = String(tag);
      const id = typeof __native.createElementIn === 'function'
        ? Number(__native.createElementIn(owner, name))
        : Number(__native.createElement(name));
      if (owner === DOCUMENT_TARGET && isHtmlElementId(id) && name.indexOf('-') >= 0) {
        upgradeElementById(id);
      }
      return wrapNode(id);
    },
    createElementNS(namespace, tag) {
      const ns = namespace === undefined || namespace === null ? '' : String(namespace);
      const owner = nodeIdOf(this);
      const name = String(tag);
      const id = typeof __native.createElementNSIn === 'function'
        ? Number(__native.createElementNSIn(owner, name, ns))
        : Number(__native.createElementNS(name, ns));
      if (owner === DOCUMENT_TARGET && name.indexOf('-') >= 0 &&
          (ns === '' || ns === 'http://www.w3.org/1999/xhtml')) {
        upgradeElementById(id);
      }
      return wrapNode(id);
    },
    createTextNode(text) {
      const owner = nodeIdOf(this);
      const id = typeof __native.createTextNodeIn === 'function'
        ? Number(__native.createTextNodeIn(owner, asString(text)))
        : Number(__native.createTextNode(asString(text)));
      return wrapNode(id);
    },
    createComment(data) {
      const owner = nodeIdOf(this);
      if (typeof __native.createCommentIn === 'function') {
        const id = Number(__native.createCommentIn(owner, asString(data)));
        return id >= 0 ? wrapNode(id) : null;
      }
      return null;
    },
    createDocumentFragment() {
      const owner = nodeIdOf(this);
      if (typeof __native.createFragmentIn === 'function') {
        const id = Number(__native.createFragmentIn(owner));
        if (id >= 0) return wrapNode(id);
      }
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
      const found = documentQuerySelectorIn(nodeIdOf(this), 'body');
      return found >= 0 ? wrapNode(found) : null;
    },
    get head() {
      const found = documentQuerySelectorIn(nodeIdOf(this), 'head');
      return found >= 0 ? wrapNode(found) : null;
    },
    get documentElement() {
      const rootId = nodeIdOf(this);
      const kids = __native.childNodes(rootId);
      for (let i = 0; i < kids.length; i++) {
        if (__native.isElement(kids[i])) return wrapNode(kids[i]);
      }
      return null;
    },
    get title() {
      const found = documentQuerySelectorIn(nodeIdOf(this), 'title');
      if (found >= 0) return attrOrNull(__native.textContent(found)) || '';
      return '';
    },
    set title(value) {
      if (nodeIdOf(this) === DOCUMENT_TARGET) {
        __native.setDocumentTitle(asString(value));
      } else {
        setDocumentTitleElement(this, asString(value));
      }
    },
    get timeline() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? documentTimeline : null;
    },
    get activeElement() {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return null;
      const found = Number(__native.activeElement());
      if (found < 0) return this.body;
      let id = found;
      let guard = 0;
      while (guard++ < 100) {
        const root = treeRootId(id);
        if (!isShadowRootId(root)) break;
        const host = shadowHostId(root);
        if (host < 0) break;
        id = host;
      }
      return wrapNode(id);
    },
    get location() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? locationObj : null;
    },
    get URL() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? __native.currentUrl() : 'about:blank';
    },
    get baseURI() {
      const id = nodeIdOf(this);
      if (id === DOCUMENT_TARGET && typeof __native.baseURL === 'function') {
        const base = String(__native.baseURL() || '');
        if (base) return base;
      }
      const url = this.URL;
      const baseEl = this.querySelector ? this.querySelector('base[href]') : null;
      if (baseEl) {
        const href = baseEl.getAttribute('href');
        if (href) {
          try {
            return new URL(href, url).href;
          } catch (_e) {
            // fall through
          }
        }
      }
      return url;
    },
    get documentURI() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? __native.currentUrl() : 'about:blank';
    },
    get currentScript() {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return null;
      if (typeof __native.currentScript !== 'function') return null;
      const id = Number(__native.currentScript());
      return id >= 0 ? wrapNode(id) : null;
    },
    get referrer() {
      return '';
    },
    get defaultView() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? windowObj : null;
    },
    get readyState() {
      return nodeIdOf(this) === DOCUMENT_TARGET ? readyState : 'complete';
    },
    get cookie() {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return '';
      return String(__native.getCookie() || '');
    },
    set cookie(value) {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return;
      __native.setCookie(asString(value));
    },
    get domain() {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return null;
      if (this.__domainOverride) return this.__domainOverride;
      try {
        const host = new URL(this.URL).hostname;
        return host ? host : null;
      } catch (_e) {
        return null;
      }
    },
    set domain(value) {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return;
      const current = this.domain;
      if (current === null || current === undefined) return;
      const next = String(value).toLowerCase();
      if (next === current || current.endsWith('.' + next)) {
        defineHidden(this, '__domainOverride', next, true);
      } else {
        throw new DOMException("Failed to set the 'domain' property on 'Document': '" + next + "' is not a suffix of the current host '" + current + "'.", 'SecurityError');
      }
    },
    get scripts() {
      return this.getElementsByTagName('script');
    },
    get forms() {
      return this.getElementsByTagName('form');
    },
    get images() {
      return this.getElementsByTagName('img');
    },
    get links() {
      return this.querySelectorAll('a[href], area[href]');
    },
    get compatMode() {
      return 'CSS1Compat';
    },
    get adoptedStyleSheets() {
      return getAdoptedStyleSheets(nodeIdOf(this));
    },
    set adoptedStyleSheets(value) {
      setAdoptedStyleSheetsForScope(nodeIdOf(this), value);
    },
    get styleSheets() {
      return collectDocumentStyleSheets(this);
    },
    get characterSet() {
      return 'UTF-8';
    },
    get charset() {
      return 'UTF-8';
    },
    get contentType() {
      if (nodeIdOf(this) === DOCUMENT_TARGET) return 'text/html';
      return this.__contentType || 'text/html';
    },
    get visibilityState() {
      return documentVisibility;
    },
    get hidden() {
      return documentHidden;
    },
    get implementation() {
      return implementationObj;
    },
    get fonts() {
      return fontFaceSet;
    },
    hasFocus() {
      return nodeIdOf(this) === DOCUMENT_TARGET;
    },
    get scrollingElement() {
      if (nodeIdOf(this) !== DOCUMENT_TARGET) return null;
      return this.documentElement || this.body || null;
    },
    get doctype() {
      const kids = this.childNodes;
      for (let i = 0; i < kids.length; i++) {
        if (kids[i].nodeType === 10) return kids[i];
      }
      return null;
    },
    elementFromPoint(x, y) {
      if (typeof __native.elementFromPoint !== 'function') return null;
      const px = Number(x);
      const py = Number(y);
      if (!isFinite(px) || !isFinite(py)) return null;
      const found = Number(__native.elementFromPoint(px, py));
      if (!(found >= 0)) return null;
      let node = wrapNode(found);
      if (!node) return null;
      // Document-level hit testing retargets nodes inside shadow trees to
      // their host (ShadowRoot.elementFromPoint returns inner nodes).
      let guard = 0;
      while (node && guard++ < 100) {
        const rootId = treeRootId(node.__nodeId);
        if (!isShadowRootId(rootId)) break;
        const host = shadowHostId(rootId);
        if (host < 0) break;
        node = wrapNode(host);
      }
      return node && node.nodeType === 1 ? node : null;
    },
    elementsFromPoint(x, y) {
      const out = [];
      let node = this.elementFromPoint(x, y);
      let guard = 0;
      while (node && guard++ < 1000) {
        if (out.indexOf(node) < 0) out.push(node);
        node = node.parentElement;
      }
      Object.defineProperty(out, 'item', {
        configurable: true, enumerable: false,
        value: function (index) {
          const i = Number(index);
          return i >= 0 && i < this.length ? this[i] : null;
        },
      });
      return out;
    },
    execCommand(_command, _showUI, _value) {
      return false;
    },
    queryCommandSupported(_command) {
      return false;
    },
    queryCommandEnabled(_command) {
      return false;
    },
    queryCommandState(_command) {
      return false;
    },
    queryCommandValue(_command) {
      return '';
    },
    hasStorageAccess() {
      return Promise.resolve(true);
    },
    importNode(node, deep) {
      if (!node || typeof node !== 'object' || typeof node.__nodeId !== 'number') {
        throw new TypeError("Failed to execute 'importNode' on 'Document': parameter 1 is not of type 'Node'.");
      }
      if (node.nodeType === 9) {
        throw new DOMException("Failed to execute 'importNode' on 'Document': The node provided is a document.", 'NotSupportedError');
      }
      const clone = cloneNodeInto(node, this, !!deep);
      if (!clone) {
        throw new DOMException("Failed to execute 'importNode' on 'Document'.", 'NotSupportedError');
      }
      return clone;
    },
    adoptNode(node) {
      if (!node || typeof node !== 'object' || typeof node.__nodeId !== 'number') {
        throw new TypeError("Failed to execute 'adoptNode' on 'Document': parameter 1 is not of type 'Node'.");
      }
      if (node.nodeType === 9) {
        throw new DOMException("Failed to execute 'adoptNode' on 'Document': The node provided is a document.", 'NotSupportedError');
      }
      const oldDoc = node.ownerDocument;
      const targetDoc = this;
      if (node.parentNode) node.parentNode.removeChild(node);
      const nodeId = nodeIdOf(node);
      const targetDocId = nodeIdOf(this);
      if (typeof __native.adoptNode === 'function') {
        __native.adoptNode(nodeId, targetDocId);
      }
      if (oldDoc !== targetDoc) {
        const ids = [];
        walkElements(nodeId, true, function (id) {
          if (nodeCache.has(id)) ids.push(id);
        });
        for (let i = 0; i < ids.length; i++) {
          const wrapper = nodeCache.get(ids[i]);
          if (wrapper && typeof wrapper.adoptedCallback === 'function') {
            try {
              wrapper.adoptedCallback.call(wrapper, oldDoc, targetDoc);
            } catch (err) {
              reportListenerError(err);
            }
          }
        }
      }
      if (targetDocId === DOCUMENT_TARGET) upgradeSubtree(nodeId);
      return node;
    },
    addEventListener(type, callback, options) {
      addListener(nodeIdOf(this), String(type), callback, options);
    },
    removeEventListener(type, callback, options) {
      removeListener(nodeIdOf(this), String(type), callback, options);
    },
  };
  Object.defineProperties(Document.prototype, Object.getOwnPropertyDescriptors(documentMethods));
  installOwnDescriptors(Document.prototype, NODE_PROTO, [
    'append', 'prepend', 'replaceChildren', 'children', 'firstElementChild',
    'lastElementChild', 'childElementCount',
  ]);
  const documentTimeline = {
    get currentTime() {
      return Math.max(0, Date.now() - perfTimeOriginWall);
    },
    get playbackRate() { return 1; },
    play() {},
    pause() {},
    cancel() {},
    finish() {},
  };
  const documentObj = Object.create(Document.prototype);
  defineHidden(documentObj, '__nodeId', DOCUMENT_TARGET, false);

  // Legacy `document.all`: an HTMLAllCollection-like object with Annex B
  // [[IsHTMLDDA]] semantics (falsy, `typeof === "undefined"`, `== null`, but
  // distinct from `undefined`). Polymer's sanitizer guard checks
  // `value === document.all`, so leaving it undefined makes `undefined` values
  // pass through the sanitizer and become innocuous strings.
  const documentAll = {
    get length() {
      if (typeof __native.getElementsByTagName !== 'function') return 0;
      return __native.getElementsByTagName('*').length;
    },
    item(index) {
      if (typeof __native.getElementsByTagName !== 'function') return null;
      const all = __native.getElementsByTagName('*');
      const i = Number(index);
      if (!isFinite(i) || i < 0 || i >= all.length) return null;
      return wrapNode(all[Math.floor(i)]);
    },
    namedItem(name) {
      const id = String(name);
      const byId = typeof documentObj.getElementById === 'function' ? documentObj.getElementById(id) : null;
      if (byId) return byId;
      if (typeof __native.getElementsByTagName !== 'function') return null;
      const all = __native.getElementsByTagName('*');
      for (let i = 0; i < all.length; i++) {
        const node = wrapNode(all[i]);
        if (node && typeof node.getAttribute === 'function' && node.getAttribute('name') === id) return node;
      }
      return null;
    },
  };
  try {
    if (typeof __native.markHTMLDDA === 'function') __native.markHTMLDDA(documentAll);
  } catch (_e) {
    // Hosts without HTMLDDA support still get a distinct object.
  }
  Object.defineProperty(documentObj, 'all', {
    configurable: true,
    enumerable: true,
    get: function () { return documentAll; },
  });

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

  function anchorUrlFor(node) {
    try {
      const raw = node.getAttribute('href') || '';
      const base = documentObj.baseURI || documentObj.URL || 'about:blank';
      return new URL(raw, base);
    } catch (_e) {
      return null;
    }
  }
  (function installAnchorUrlProperties() {
    const props = ['protocol', 'username', 'password', 'host', 'hostname', 'port', 'pathname', 'search', 'hash', 'origin'];
    const descriptors = {};
    for (let i = 0; i < props.length; i++) {
      const prop = props[i];
      descriptors[prop] = {
        configurable: true,
        enumerable: true,
        get: function () {
          const url = anchorUrlFor(this);
          if (!url) return '';
          const value = url[prop];
          return value === undefined || value === null ? '' : String(value);
        },
        set: function (value) {
          const url = anchorUrlFor(this);
          if (!url) return;
          try {
            url[prop] = String(value);
            this.setAttribute('href', url.href);
          } catch (_e) {}
        },
      };
    }
    Object.defineProperties(HTMLAnchorElement.prototype, descriptors);
    Object.defineProperties(HTMLAreaElement.prototype, descriptors);
  })();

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
      return currentOriginValue();
    },
    assign(url) {
      __native.navigate(String(url));
    },
    replace(url) {
      if (typeof __native.replaceLocation === 'function') {
        __native.replaceLocation(String(url));
      } else {
        __native.navigate(String(url));
      }
    },
    reload() {
      if (typeof __native.reloadPage === 'function') {
        __native.reloadPage();
      } else {
        __native.navigate(__native.currentUrl());
      }
    },
    toString() {
      return __native.currentUrl();
    },
  };

  let historyState = null;
  let historyStateCache;
  let historyPendingPushes = 0;
  let historyLastNativeLength = -1;

  function parseNativeHistoryState() {
    if (typeof __native.historyState === 'function') {
      try {
        const raw = String(__native.historyState());
        return raw ? JSON.parse(raw) : null;
      } catch (_e) {
        return null;
      }
    }
    return historyState;
  }

  function nativeHistoryLength() {
    if (typeof __native.historyLength !== 'function') return 1;
    return Math.max(1, Number(__native.historyLength()) || 1);
  }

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
      if (historyStateCache !== undefined) return historyStateCache;
      return parseNativeHistoryState();
    },
    get length() {
      const nativeLen = nativeHistoryLength();
      if (historyLastNativeLength === -1) {
        historyLastNativeLength = nativeLen;
      } else if (nativeLen !== historyLastNativeLength) {
        historyLastNativeLength = nativeLen;
        historyPendingPushes = 0;
      }
      return Math.max(1, nativeLen + historyPendingPushes);
    },
    pushState(state, _title, url) {
      const ok = __native.pushState(
        historyArgs(state),
        url === undefined || url === null ? undefined : String(url)
      );
      if (ok) {
        historyState = state === undefined ? null : state;
        historyStateCache = historyState;
        historyPendingPushes += 1;
      }
    },
    replaceState(state, _title, url) {
      const ok = __native.replaceState(
        historyArgs(state),
        url === undefined || url === null ? undefined : String(url)
      );
      if (ok) {
        historyState = state === undefined ? null : state;
        historyStateCache = historyState;
      }
    },
    back() {
      historyPendingPushes = 0;
      historyStateCache = undefined;
      __native.historyBack();
    },
    forward() {
      historyPendingPushes = 0;
      historyStateCache = undefined;
      __native.historyForward();
    },
    go(delta) {
      const d = Number(delta) || 0;
      historyPendingPushes = 0;
      historyStateCache = undefined;
      if (d === 0) {
        if (typeof __native.reloadPage === 'function') __native.reloadPage();
        else __native.navigate(__native.currentUrl());
        return;
      }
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
      // Errors (including DOMException and Error subclasses) stringify as
      // JSON `{}` because name/message/stack are non-enumerable. Format them
      // explicitly so caught exceptions are diagnosable in logs.
      try {
        if (value instanceof Error || (typeof value.stack === 'string' && typeof value.name === 'string')) {
          const name = value.name === undefined || value.name === null ? 'Error' : String(value.name);
          const message = value.message === undefined || value.message === null ? '' : String(value.message);
          let text = message ? name + ': ' + message : name;
          if (typeof value.stack === 'string' && value.stack !== '') {
            text += '\n' + value.stack;
          }
          return text;
        }
      } catch (_e) {
        // fall through
      }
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
  let timerRunGeneration = 0;
  const timers = new Map();

  function normalizeDelay(delay) {
    let d = Number(delay);
    if (!isFinite(d) || d < 0) d = 0;
    return d;
  }

  function notifyNextTimerDue() {
    if (typeof __native.setNextTimerDue !== 'function') return;
    let minDue = null;
    for (const entry of timers) {
      const due = entry[1].due;
      if (minDue === null || due < minDue) minDue = due;
    }
    __native.setNextTimerDue(minDue);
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
      createdRun: timerRunGeneration,
    });
    notifyNextTimerDue();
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
    if (timers.delete(Number(id))) notifyNextTimerDue();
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
      createdRun: timerRunGeneration,
    });
    notifyNextTimerDue();
    return id;
  }

  function structuredCloneFn(value) {
    const seen = new Map();
    const clone = function (input) {
      if (input === null || typeof input !== 'object') {
        if (typeof input === 'function' || typeof input === 'symbol') {
          throw new DOMException('The object could not be cloned.', 'DataCloneError');
        }
        return input;
      }
      if (seen.has(input)) return seen.get(input);
      if (input instanceof Date) return new Date(input.getTime());
      if (input instanceof RegExp) {
        const copy = new RegExp(input.source, input.flags);
        copy.lastIndex = input.lastIndex;
        return copy;
      }
      if (input instanceof ArrayBuffer) return input.slice(0);
      if (typeof ArrayBuffer !== 'undefined' && ArrayBuffer.isView && ArrayBuffer.isView(input)) {
        const buffer = input.buffer.slice(input.byteOffset, input.byteOffset + input.byteLength);
        if (input instanceof DataView) return new DataView(buffer);
        if (typeof input.constructor === 'function') {
          try {
            return new input.constructor(buffer);
          } catch (_e) {
            // fall through
          }
        }
        return buffer;
      }
      if (input instanceof Map) {
        const copy = new Map();
        seen.set(input, copy);
        input.forEach(function (v, k) { copy.set(clone(k), clone(v)); });
        return copy;
      }
      if (input instanceof Set) {
        const copy = new Set();
        seen.set(input, copy);
        input.forEach(function (v) { copy.add(clone(v)); });
        return copy;
      }
      if (Array.isArray(input)) {
        const copy = new Array(input.length);
        seen.set(input, copy);
        for (let i = 0; i < input.length; i++) {
          if (i in input) copy[i] = clone(input[i]);
        }
        return copy;
      }
      if (typeof input.nodeType === 'number' && typeof input.__nodeId === 'number') {
        throw new DOMException('The object could not be cloned.', 'DataCloneError');
      }
      const copy = {};
      seen.set(input, copy);
      const keys = Object.keys(input);
      for (let i = 0; i < keys.length; i++) {
        copy[keys[i]] = clone(input[keys[i]]);
      }
      return copy;
    };
    return clone(value);
  }

  function queueMicrotaskFn(callback) {
    if (typeof callback !== 'function') throw new TypeError('queueMicrotask requires a function');
    Promise.resolve().then(function () {
      try {
        callback();
      } catch (err) {
        reportErrorEvent(err, null);
      }
    });
  }

  function runTimersInternal(nowValue) {
    const now = Number(nowValue);
    lastNow = now;
    timerRunGeneration++;
    const runId = timerRunGeneration;
    let budget = 10000;
    for (;;) {
      let nextId = -1;
      let nextTimer = null;
      for (const entry of timers) {
        const id = entry[0];
        const t = entry[1];
        if (t.createdRun === runId) continue;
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
      try {
        if (nextTimer.passTime) {
          nextTimer.callback.call(null, now);
        } else {
          nextTimer.callback.apply(null, nextTimer.args);
        }
      } catch (err) {
        try {
          reportErrorEvent(err, null);
        } catch (_e) {
          // ignore reporting failures and keep draining timers
        }
      }
    }
    notifyNextTimerDue();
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
    // Chromium treats the implicit navigationStart mark as time 0 even when
    // it is not present in performance.getEntriesByType('mark').
    if (name === 'navigationStart') {
      return { entryType: 'mark', name: 'navigationStart', startTime: 0, duration: 0 };
    }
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

  const performanceObservers = [];

  function notifyPerformanceObservers(entry) {
    for (let i = 0; i < performanceObservers.length; i++) {
      const obs = performanceObservers[i];
      if (!obs._active) continue;
      let match = false;
      if (obs._type) match = obs._type === entry.entryType;
      else if (obs._entryTypes.length) match = obs._entryTypes.indexOf(entry.entryType) >= 0;
      if (!match) continue;
      obs._queue.push(performanceEntryObject(entry));
      if (!obs._scheduled) {
        obs._scheduled = true;
        queueMicrotaskFn(function () {
          obs._scheduled = false;
          const records = obs._queue.splice(0);
          if (!records.length || !obs._active) return;
          try {
            obs._callback.call(obs, records, obs);
          } catch (err) {
            reportErrorEvent(err, null);
          }
        });
      }
    }
  }

  function PerformanceObserver(callback) {
    if (!(this instanceof PerformanceObserver)) {
      throw new TypeError("Failed to construct 'PerformanceObserver': Please use the 'new' operator.");
    }
    if (typeof callback !== 'function') {
      throw new TypeError("Failed to construct 'PerformanceObserver': parameter 1 is not a function.");
    }
    defineHidden(this, '_callback', callback, false);
    defineHidden(this, '_type', '', true);
    defineHidden(this, '_entryTypes', [], true);
    defineHidden(this, '_queue', [], true);
    defineHidden(this, '_active', false, true);
    defineHidden(this, '_scheduled', false, true);
    performanceObservers.push(this);
  }
  PerformanceObserver.prototype.observe = function (options) {
    const opts = options && typeof options === 'object' ? options : {};
    const entryTypes = Array.isArray(opts.entryTypes) ? opts.entryTypes.map(String) : [];
    const type = opts.type !== undefined && opts.type !== null ? String(opts.type) : '';
    if (!type && entryTypes.length === 0) {
      throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': The options object must have a 'type' or 'entryTypes' member.");
    }
    if (type && entryTypes.length > 0) {
      throw new TypeError("Failed to execute 'observe' on 'PerformanceObserver': The options object cannot have both 'type' and 'entryTypes'.");
    }
    this._type = type;
    this._entryTypes = entryTypes;
    this._active = true;
  };
  PerformanceObserver.prototype.disconnect = function () {
    this._active = false;
    this._queue = [];
  };
  PerformanceObserver.prototype.takeRecords = function () {
    return this._queue.splice(0);
  };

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
      notifyPerformanceObservers(entry);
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
      notifyPerformanceObservers(entry);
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
  URL.createObjectURL = function (obj) {
    if (obj instanceof MediaSource) {
      const url = typeof __native.mseCreateObjectUrl === 'function'
        ? String(__native.mseCreateObjectUrl(obj._id)) : '';
      if (!url) throw new DOMException('MediaSource is not supported', 'NotSupportedError');
      obj._objectUrls.push(url);
      return url;
    }
    throw new TypeError("Failed to execute 'createObjectURL' on 'URL': Overload resolution failed.");
  };
  URL.revokeObjectURL = function (url) {
    if (typeof __native.mseRevokeObjectUrl === 'function') {
      __native.mseRevokeObjectUrl(String(url));
    }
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
      defineHidden(this, '_pending', new Uint8Array(0), true);
      defineHidden(this, '_bomHandled', false, true);
    }
    decode(input, options) {
      const stream = !!(options && typeof options === 'object' && options.stream);
      let bytes;
      if (input === undefined || input === null) {
        bytes = new Uint8Array(0);
      } else if (input instanceof ArrayBuffer) {
        bytes = new Uint8Array(input);
      } else if (ArrayBuffer.isView(input)) {
        bytes = new Uint8Array(input.buffer, input.byteOffset, input.byteLength);
      } else {
        bytes = new Uint8Array(input);
      }
      if (this.encoding !== 'utf-8') {
        let out = '';
        for (let i = 0; i < bytes.length; i++) {
          const b = bytes[i];
          const cp = b >= 0x80 && b <= 0x9F ? WINDOWS_1252[b - 0x80] : b;
          out += String.fromCharCode(cp);
        }
        return out;
      }
      const pending = this._pending;
      let combined;
      if (pending.length > 0) {
        combined = new Uint8Array(pending.length + bytes.length);
        combined.set(pending, 0);
        combined.set(bytes, pending.length);
      } else {
        combined = bytes;
      }
      if (!stream) {
        this._pending = new Uint8Array(0);
        if (combined.length === 0) return '';
        if (!this._bomHandled) {
          this._bomHandled = true;
          return decodeUtf8Bytes(combined, this.fatal, this.ignoreBOM);
        }
        return decodeUtf8Bytes(combined, this.fatal, true);
      }
      // Keep a possibly incomplete trailing UTF-8 sequence for the next call.
      let cut = combined.length;
      const scanStart = Math.max(0, combined.length - 3);
      for (let i = combined.length - 1; i >= scanStart; i--) {
        const b = combined[i];
        let need = 0;
        if (b >= 0xC2 && b <= 0xDF) need = 1;
        else if (b >= 0xE0 && b <= 0xEF) need = 2;
        else if (b >= 0xF0 && b <= 0xF4) need = 3;
        else if (b >= 0x80 && b <= 0xBF) continue;
        else { cut = combined.length; break; }
        if (combined.length - i - 1 < need) {
          // Only trim when the bytes after the lead are valid continuations
          // (otherwise let decodeUtf8Bytes emit U+FFFD).
          let valid = true;
          for (let k = i + 1; k < combined.length; k++) {
            if ((combined[k] & 0xC0) !== 0x80) { valid = false; break; }
          }
          if (valid) cut = i;
        }
        break;
      }
      const tail = combined.slice(cut);
      this._pending = tail;
      if (cut === 0) return '';
      const prefix = combined.subarray(0, cut);
      if (!this._bomHandled) {
        this._bomHandled = true;
        return decodeUtf8Bytes(prefix, this.fatal, this.ignoreBOM);
      }
      return decodeUtf8Bytes(prefix, this.fatal, true);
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

  // Expose standard Request members on the prototype so feature detection
  // such as `'keepalive' in Request.prototype` behaves like browsers.
  Request.prototype.keepalive = false;
  Request.prototype.credentials = 'same-origin';
  Request.prototype.mode = 'cors';
  Request.prototype.cache = 'default';
  Request.prototype.redirect = 'follow';
  Request.prototype.referrer = 'about:client';
  Request.prototype.referrerPolicy = '';
  Request.prototype.integrity = '';
  Request.prototype.signal = null;

  // -------------------------------------------------------------------
  // ReadableStream (default reader, pull/cancel/tee) + native fetch stream
  // -------------------------------------------------------------------
  const nativeStreamRecords = new Map();

  class ReadableStreamDefaultReader {
    constructor(stream) {
      if (!(stream instanceof ReadableStream)) {
        throw new TypeError("Failed to construct 'ReadableStreamDefaultReader': parameter 1 is not of type 'ReadableStream'.");
      }
      if (stream._reader !== null) {
        throw new TypeError('ReadableStream is locked');
      }
      defineHidden(this, '_stream', stream, false);
      defineHidden(this, '_released', false, true);
      stream._reader = this;
    }
    get closed() {
      const stream = this._stream;
      return new Promise(function (resolve, reject) {
        if (stream._state === 'closed') resolve();
        else if (stream._state === 'errored') reject(stream._storedError);
        else stream._closedWaiters.push({ resolve: resolve, reject: reject });
      });
    }
    read() {
      const stream = this._stream;
      if (this._released) return Promise.reject(new TypeError('Reader has been released'));
      if (typeof stream._onRead === 'function') stream._onRead();
      if (stream._state === 'errored') return Promise.reject(stream._storedError);
      if (stream._queue.length > 0) {
        const value = stream._queue.shift();
        stream._queueSize -= 1;
        stream._maybePull();
        return Promise.resolve({ value: value, done: false });
      }
      if (stream._state === 'closed') return Promise.resolve({ value: undefined, done: true });
      return new Promise(function (resolve, reject) {
        stream._pendingReads.push({ resolve: resolve, reject: reject });
        stream._maybePull();
      });
    }
    cancel(reason) {
      const stream = this._stream;
      if (stream._state === 'errored') return Promise.reject(stream._storedError);
      return stream._cancel(reason);
    }
    releaseLock() {
      const stream = this._stream;
      if (stream._pendingReads.length > 0) {
        throw new TypeError('Cannot release a reader with pending read requests');
      }
      stream._reader = null;
      this._released = true;
    }
  }

  class ReadableStream {
    constructor(underlyingSource, strategy) {
      const source = underlyingSource && typeof underlyingSource === 'object' ? underlyingSource : {};
      const opts = strategy && typeof strategy === 'object' ? strategy : {};
      const hwm = opts.highWaterMark === undefined ? 1 : Number(opts.highWaterMark);
      defineHidden(this, '_source', source, false);
      defineHidden(this, '_queue', [], true);
      defineHidden(this, '_queueSize', 0, true);
      defineHidden(this, '_hwm', isFinite(hwm) && hwm >= 0 ? hwm : 1, false);
      defineHidden(this, '_state', 'readable', true);
      defineHidden(this, '_storedError', undefined, true);
      defineHidden(this, '_reader', null, true);
      defineHidden(this, '_pendingReads', [], false);
      defineHidden(this, '_closedWaiters', [], false);
      defineHidden(this, '_pulling', false, true);
      defineHidden(this, '_pullAgain', false, true);
      const self = this;
      const controller = {
        get desiredSize() {
          if (self._state === 'errored') return null;
          if (self._state === 'closed') return 0;
          return self._hwm - self._queueSize;
        },
        enqueue: function (chunk) {
          if (self._state === 'closed') throw new TypeError('Cannot enqueue into a closed stream');
          if (self._state === 'errored') throw new TypeError('Cannot enqueue into an errored stream');
          if (self._pendingReads.length > 0) {
            self._pendingReads.shift().resolve({ value: chunk, done: false });
          } else {
            self._queue.push(chunk);
            self._queueSize += 1;
          }
          self._maybePull();
        },
        close: function () {
          if (self._state !== 'readable') return;
          self._state = 'closed';
          while (self._pendingReads.length > 0) {
            self._pendingReads.shift().resolve({ value: undefined, done: true });
          }
          while (self._closedWaiters.length > 0) self._closedWaiters.shift().resolve();
        },
        error: function (e) {
          if (self._state !== 'readable') return;
          self._state = 'errored';
          self._storedError = e;
          self._queue = [];
          self._queueSize = 0;
          while (self._pendingReads.length > 0) self._pendingReads.shift().reject(e);
          while (self._closedWaiters.length > 0) self._closedWaiters.shift().reject(e);
        },
      };
      defineHidden(this, '_controller', controller, false);
      if (typeof source.start === 'function') {
        try {
          const p = source.start(controller);
          if (p && typeof p.then === 'function') {
            p.then(undefined, function (e) { controller.error(e); });
          }
        } catch (e) {
          controller.error(e);
        }
      }
      if (this._state === 'readable' && this._hwm > 0) this._maybePull();
    }
    get locked() { return this._reader !== null; }
    getReader() { return new ReadableStreamDefaultReader(this); }
    cancel(reason) {
      if (this._reader !== null) return Promise.reject(new TypeError('ReadableStream is locked'));
      return this._cancel(reason);
    }
    _cancel(reason) {
      if (this._state === 'closed') return Promise.resolve();
      if (this._state === 'errored') return Promise.reject(this._storedError);
      if (typeof this._onRead === 'function') this._onRead();
      this._state = 'closed';
      this._queue = [];
      this._queueSize = 0;
      while (this._pendingReads.length > 0) {
        this._pendingReads.shift().resolve({ value: undefined, done: true });
      }
      while (this._closedWaiters.length > 0) this._closedWaiters.shift().resolve();
      const source = this._source;
      if (source && typeof source.cancel === 'function') {
        try {
          const p = source.cancel(reason);
          if (p && typeof p.then === 'function') return p.then(function () {}, function () {});
        } catch (_e) {}
      }
      return Promise.resolve();
    }
    _maybePull() {
      const self = this;
      if (this._state !== 'readable') return;
      if (this._pulling) { this._pullAgain = true; return; }
      const desired = this._hwm - this._queueSize;
      if (desired <= 0 && this._pendingReads.length === 0) return;
      const source = this._source;
      if (!source || typeof source.pull !== 'function') return;
      this._pulling = true;
      this._pullAgain = false;
      let result;
      try {
        result = source.pull(this._controller);
      } catch (e) {
        this._pulling = false;
        this._controller.error(e);
        return;
      }
      if (result && typeof result.then === 'function') {
        result.then(function () {
          self._pulling = false;
          if (self._pullAgain) { self._pullAgain = false; self._maybePull(); }
        }, function (e) {
          self._pulling = false;
          self._controller.error(e);
        });
      } else {
        this._pulling = false;
        if (this._pullAgain) { this._pullAgain = false; this._maybePull(); }
      }
    }
    tee() {
      const reader = this.getReader();
      const controllers = [null, null];
      const cancelled = [false, false];
      let pumping = false;
      const makeBranch = function (index) {
        return new ReadableStream({
          start: function (controller) { controllers[index] = controller; },
          pull: function () { pump(); },
          cancel: function () {
            cancelled[index] = true;
            if (cancelled[0] && cancelled[1]) reader.cancel();
            else pump();
          },
        });
      };
      const branch1 = makeBranch(0);
      const branch2 = makeBranch(1);
      function pump() {
        if (pumping) return;
        if (cancelled[0] && cancelled[1]) return;
        if (!controllers[0] || !controllers[1]) return;
        const want0 = cancelled[0] || controllers[0].desiredSize > 0;
        const want1 = cancelled[1] || controllers[1].desiredSize > 0;
        // Read when at least one branch wants data; the other branch buffers
        // chunks until it is read (matching standard tee semantics so reading
        // one clone to completion cannot deadlock).
        if (!want0 && !want1) return;
        pumping = true;
        reader.read().then(function (result) {
          pumping = false;
          if (result.done) {
            if (!cancelled[0]) controllers[0].close();
            if (!cancelled[1]) controllers[1].close();
            return;
          }
          if (!cancelled[0]) { try { controllers[0].enqueue(result.value); } catch (_e) {} }
          if (!cancelled[1]) { try { controllers[1].enqueue(result.value); } catch (_e) {} }
          pump();
        }, function (e) {
          pumping = false;
          if (!cancelled[0]) controllers[0].error(e);
          if (!cancelled[1]) controllers[1].error(e);
        });
      }
      pump();
      return [branch1, branch2];
    }
  }
  if (typeof Symbol.asyncIterator === 'symbol') {
    ReadableStream.prototype[Symbol.asyncIterator] = function () {
      const reader = this.getReader();
      return {
        next: function () { return reader.read(); },
        return: function () {
          try { reader.releaseLock(); } catch (_e) {}
          return Promise.resolve({ value: undefined, done: true });
        },
      };
    };
  }

  function attachBodyUsed(stream, response) {
    if (!stream) return;
    defineHidden(stream, '_onRead', function () { response._bodyUsed = true; }, true);
  }

  function nativeFetchStream(id, record) {
    return new ReadableStream({
      start: function (controller) { record.controller = controller; },
      pull: function () {
        if (typeof __native.streamPull === 'function') __native.streamPull(id);
      },
      cancel: function (_reason) {
        record.cancelled = true;
        record.finished = true;
        if (record.removeAbort) record.removeAbort();
        if (typeof __native.streamCancel === 'function') __native.streamCancel(id);
        nativeStreamRecords.delete(id);
      },
    }, { highWaterMark: 1 });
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
      defineHidden(this, '_bodyStream', undefined, true);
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
    get body() {
      if (this._bodyStream === undefined) {
        if (this._bodyBytes === null) {
          this._bodyStream = null;
        } else {
          const bytes = this._bodyBytes;
          this._bodyStream = new ReadableStream({
            start: function (controller) {
              if (bytes.length > 0) controller.enqueue(copyBytes(bytes));
              controller.close();
            },
          });
          attachBodyUsed(this._bodyStream, this);
        }
      }
      return this._bodyStream;
    }
    _consumeBody() {
      if (this._bodyUsed) {
        return Promise.reject(new TypeError('Body has already been consumed.'));
      }
      this._bodyUsed = true;
      const stream = this._bodyStream;
      if (stream !== undefined && stream !== null) {
        if (stream.locked) {
          return Promise.reject(new TypeError('Body stream is locked.'));
        }
        const reader = stream.getReader();
        const chunks = [];
        let total = 0;
        const readMore = function () {
          return reader.read().then(function (result) {
            if (result.done) {
              try { reader.releaseLock(); } catch (_e) {}
              return concatBytes(chunks);
            }
            const value = result.value;
            let bytes;
            if (value instanceof Uint8Array) bytes = value;
            else if (value instanceof ArrayBuffer) bytes = new Uint8Array(value);
            else if (ArrayBuffer.isView(value)) bytes = new Uint8Array(value.buffer, value.byteOffset, value.byteLength);
            else bytes = encodeUtf8Bytes(String(value));
            chunks.push(copyBytes(bytes));
            total += bytes.length;
            if (total > 64 * 1024 * 1024) {
              return Promise.reject(new RangeError('Response body too large'));
            }
            return readMore();
          });
        };
        return readMore();
      }
      const bytes = this._bodyBytes || new Uint8Array(0);
      return Promise.resolve(copyBytes(bytes));
    }
    arrayBuffer() {
      return this._consumeBody().then(function (bytes) { return bytes.buffer; });
    }
    bytes() {
      return this._consumeBody();
    }
    text() {
      return this._consumeBody().then(function (bytes) {
        return decodeUtf8Bytes(bytes, false, false);
      });
    }
    json() {
      return this._consumeBody().then(function (bytes) {
        return JSON.parse(decodeUtf8Bytes(bytes, false, false));
      });
    }
    blob() {
      const self = this;
      return this._consumeBody().then(function (bytes) {
        return new Blob([bytes], { type: self.headers.get('content-type') || '' });
      });
    }
    clone() {
      if (this._bodyUsed) throw new TypeError('Cannot clone a Response whose body has already been used.');
      if (this._bodyStream !== undefined && this._bodyStream !== null) {
        // `tee()` reads the source stream internally; that internal read must
        // not mark either Response's body as used.
        defineHidden(this._bodyStream, '_onRead', undefined, true);
        const branches = this._bodyStream.tee();
        this._bodyStream = branches[1];
        const copy = new Response(null, {
          status: this.status,
          statusText: this.statusText,
          headers: this.headers,
          url: this.url,
          type: this.type,
          redirected: this.redirected,
        });
        defineHidden(copy, '_bodyStream', branches[0], true);
        attachBodyUsed(this._bodyStream, this);
        attachBodyUsed(copy._bodyStream, copy);
        return copy;
      }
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

  function headersToFlat(headers) {
    const flat = [];
    if (!headers) return flat;
    if (headers instanceof Headers) {
      headers.forEach(function (value, name) {
        flat.push(String(name));
        flat.push(String(value));
      });
      return flat;
    }
    if (Array.isArray(headers)) {
      for (let i = 0; i < headers.length; i++) {
        const pair = headers[i];
        if (pair && pair.length >= 2) {
          flat.push(String(pair[0]));
          flat.push(String(pair[1]));
        }
      }
      return flat;
    }
    if (typeof headers === 'object') {
      const keys = Object.keys(headers);
      for (let i = 0; i < keys.length; i++) {
        flat.push(String(keys[i]));
        flat.push(String(headers[keys[i]]));
      }
    }
    return flat;
  }

  function headersFromFlat(flat) {
    const headers = new Headers();
    if (Array.isArray(flat)) {
      for (let i = 0; i + 1 < flat.length; i += 2) {
        headers.append(String(flat[i]), String(flat[i + 1]));
      }
    }
    return headers;
  }

  function nativeFetchRaw(url, method, bodyBytes, headers, credentials, mode, redirect) {
    let body = null;
    if (bodyBytes !== null && bodyBytes !== undefined) {
      body = bytesToBase64(bodyBytes);
    }
    const flatHeaders = headersToFlat(headers);
    const packedHeaders = [];
    for (let i = 0; i + 1 < flatHeaders.length; i += 2) {
      packedHeaders.push(flatHeaders[i] + '\x1f' + flatHeaders[i + 1]);
    }
    const packedOptions = String(credentials || 'same-origin') + '\x1f' +
      String(mode || 'cors') + '\x1f' + String(redirect || 'follow');
    const raw = __native.fetch(
      String(url),
      String(method || 'GET'),
      body,
      packedHeaders.join('\x1e'),
      packedOptions
    );
    if (raw.error !== undefined && raw.error !== null) {
      return { error: String(raw.error) };
    }
    return {
      ok: !!raw.ok,
      status: Number(raw.status) || 0,
      statusText: raw.statusText === undefined || raw.statusText === null ? '' : String(raw.statusText),
      url: raw.url === undefined || raw.url === null ? '' : String(raw.url),
      contentType: raw.contentType === undefined || raw.contentType === null || raw.contentType === ''
        ? null
        : String(raw.contentType),
      headers: Array.isArray(raw.headers) ? raw.headers : [],
      type: raw.type === undefined || raw.type === null || raw.type === '' ? 'basic' : String(raw.type),
      redirected: !!raw.redirected,
      body: raw.body,
    };
  }

  function responseFromRaw(raw) {
    const bytes = raw.body instanceof ArrayBuffer
      ? new Uint8Array(raw.body)
      : new Uint8Array(0);
    const headers = headersFromFlat(raw.headers);
    if (raw.contentType && !headers.has('content-type')) headers.set('content-type', raw.contentType);
    const response = new Response(null, {
      status: raw.status,
      statusText: raw.statusText || '',
      headers: headers,
      url: raw.url,
      type: raw.type || 'basic',
      redirected: !!raw.redirected,
    });
    defineHidden(response, '_bodyBytes', copyBytes(bytes), true);
    return response;
  }

  function nativeFetchStartRaw(url, method, bodyBytes, headers, credentials, mode, redirect) {
    if (typeof __native.fetchStart !== 'function') return { unsupported: true };
    let body = null;
    if (bodyBytes !== null && bodyBytes !== undefined) {
      body = bytesToBase64(bodyBytes);
    }
    const flatHeaders = headersToFlat(headers);
    const packedHeaders = [];
    for (let i = 0; i + 1 < flatHeaders.length; i += 2) {
      packedHeaders.push(flatHeaders[i] + '\x1f' + flatHeaders[i + 1]);
    }
    const packedOptions = String(credentials || 'same-origin') + '\x1f' +
      String(mode || 'cors') + '\x1f' + String(redirect || 'follow');
    const raw = __native.fetchStart(
      String(url),
      String(method || 'GET'),
      body,
      packedHeaders.join('\x1e'),
      packedOptions
    );
    if (raw && raw.id !== undefined && raw.id !== null) return { id: Number(raw.id) };
    if (raw && raw.error !== undefined && raw.error !== null) return { error: String(raw.error) };
    return { unsupported: true };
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
    const streaming = !request.keepalive &&
      typeof __native.streamingFetchSupported === 'function' &&
      !!__native.streamingFetchSupported();
    if (streaming) {
      const raw = nativeFetchStartRaw(
        request.url,
        request.method,
        request._bodyBytes,
        request.headers,
        request.credentials,
        request.mode,
        request.redirect
      );
      if (raw.unsupported) {
        // Fall through to the legacy blocking path below.
      } else if (raw.error !== undefined) {
        return Promise.reject(new TypeError(raw.error || 'Failed to fetch'));
      } else {
        const id = raw.id;
        return new Promise(function (resolve, reject) {
          const record = {
            id: id,
            resolve: resolve,
            reject: reject,
            signal: request.signal || null,
            response: null,
            controller: null,
            headersResolved: false,
            finished: false,
            cancelled: false,
            abortReason: null,
            removeAbort: null,
          };
          nativeStreamRecords.set(id, record);
          if (request.signal) {
            const onAbort = function () {
              if (record.finished || record.cancelled) return;
              const reason = request.signal.reason ||
                new DOMException('The operation was aborted.', 'AbortError');
              record.abortReason = reason;
              record.finished = true;
              record.cancelled = true;
              if (record.removeAbort) record.removeAbort();
              if (typeof __native.streamCancel === 'function') __native.streamCancel(id);
              nativeStreamRecords.delete(id);
              if (!record.headersResolved) {
                reject(reason);
              } else if (record.controller) {
                try { record.controller.error(reason); } catch (_e) {}
              }
            };
            request.signal.addEventListener('abort', onAbort);
            record.removeAbort = function () {
              request.signal.removeEventListener('abort', onAbort);
            };
            if (request.signal.aborted) onAbort();
          }
        });
      }
    }
    const raw = nativeFetchRaw(
      request.url,
      request.method,
      request._bodyBytes,
      request.headers,
      request.credentials,
      request.mode,
      request.redirect
    );
    if (raw.error !== undefined) {
      return Promise.reject(new TypeError(raw.error || 'Failed to fetch'));
    }
    if (request.signal && request.signal.aborted) {
      return Promise.reject(request.signal.reason || new DOMException('The operation was aborted.', 'AbortError'));
    }
    return Promise.resolve(responseFromRaw(raw));
  }

  // Native streaming fetch hooks called by the engine's JS worker.
  windowObj.__browser_stream_headers = function (
    id, status, statusText, url, contentType, flatHeaders, meta
  ) {
    const record = nativeStreamRecords.get(id);
    if (!record || record.finished || record.headersResolved) return;
    const metaParts = String(meta === undefined || meta === null ? '' : meta).split('\x1f');
    const responseType = metaParts[0] || 'basic';
    const redirected = metaParts[1] === '1';
    const headers = headersFromFlat(flatHeaders);
    if (contentType && !headers.has('content-type')) headers.set('content-type', contentType);
    const stream = nativeFetchStream(id, record);
    const response = new Response(null, {
      status: Number(status) || 0,
      statusText: statusText === undefined || statusText === null ? '' : String(statusText),
      headers: headers,
      url: url === undefined || url === null ? '' : String(url),
      type: responseType,
      redirected: redirected,
    });
    defineHidden(response, '_bodyStream', stream, true);
    attachBodyUsed(stream, response);
    record.response = response;
    record.headersResolved = true;
    record.resolve(response);
  };
  windowObj.__browser_stream_chunk = function (id, buffer) {
    const record = nativeStreamRecords.get(id);
    if (!record || record.finished || record.cancelled) return;
    let bytes;
    if (buffer instanceof ArrayBuffer) bytes = new Uint8Array(buffer);
    else if (ArrayBuffer.isView(buffer)) bytes = new Uint8Array(buffer.buffer, buffer.byteOffset, buffer.byteLength);
    else bytes = new Uint8Array(0);
    if (record.controller) {
      try { record.controller.enqueue(bytes); } catch (_e) {}
    }
  };
  windowObj.__browser_stream_end = function (id) {
    const record = nativeStreamRecords.get(id);
    if (!record) return;
    record.finished = true;
    if (record.removeAbort) record.removeAbort();
    nativeStreamRecords.delete(id);
    if (record.controller) {
      try { record.controller.close(); } catch (_e) {}
    }
  };
  windowObj.__browser_stream_error = function (id, message, aborted) {
    const record = nativeStreamRecords.get(id);
    if (!record) return;
    record.finished = true;
    if (record.removeAbort) record.removeAbort();
    nativeStreamRecords.delete(id);
    let reason;
    if (record.abortReason) {
      reason = record.abortReason;
    } else if (record.signal && record.signal.aborted) {
      reason = record.signal.reason ||
        new DOMException('The operation was aborted.', 'AbortError');
    } else {
      reason = new TypeError(message || 'Failed to fetch');
    }
    if (!record.headersResolved) {
      record.reject(reason);
    } else if (record.controller) {
      try { record.controller.error(reason); } catch (_e) {}
    }
  };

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
    defineHidden(this, '_responseHeaders', new Headers(), true);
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
    this._responseHeaders = new Headers();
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
    const requestHeaders = new Headers();
    for (let i = 0; i < this._requestHeaders.length; i++) {
      requestHeaders.append(this._requestHeaders[i][0], this._requestHeaders[i][1]);
    }
    if (this._requestContentType && !requestHeaders.has('content-type')) {
      requestHeaders.set('content-type', this._requestContentType);
    }
    const credentials = this.withCredentials ? 'include' : 'same-origin';
    const raw = nativeFetchRaw(
      this._url,
      this._method,
      this._requestBodyBytes,
      requestHeaders,
      credentials,
      'cors',
      'follow'
    );
    if (this._aborted) return;
    if (raw.error !== undefined) {
      this._status = 0;
      this._statusText = '';
      this._responseText = '';
      this._response = null;
      this._responseHeaders = new Headers();
      this._sendFlag = false;
      this._setState(4);
      this._dispatchUpload('error', 0, 0);
      this._dispatch('error', 0, 0);
      this._dispatch('loadend', 0, 0);
      return;
    }
    this._status = raw.status;
    this._statusText = raw.statusText || '';
    this._responseURL = raw.url;
    this._contentType = raw.contentType;
    this._responseHeaders = headersFromFlat(raw.headers);
    if (raw.contentType && !this._responseHeaders.has('content-type')) {
      this._responseHeaders.set('content-type', raw.contentType);
    }
    const total = raw.body instanceof ArrayBuffer ? raw.body.byteLength : 0;
    this._setState(2);
    this._setState(3);
    const type = this._responseType;
    if (type === 'json') {
      const text = raw.body instanceof ArrayBuffer ? decodeUtf8Bytes(new Uint8Array(raw.body), false, false) : '';
      this._responseText = text;
      try {
        this._response = JSON.parse(text);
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
      const text = raw.body instanceof ArrayBuffer ? decodeUtf8Bytes(new Uint8Array(raw.body), false, false) : '';
      this._responseText = text;
      this._response = text;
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
    return this._responseHeaders.get(String(name));
  };
  XMLHttpRequest.prototype.getAllResponseHeaders = function () {
    if (this._readyState < 2) return '';
    const lines = [];
    this._responseHeaders.forEach(function (value, name) {
      lines.push(String(name).toLowerCase() + ': ' + String(value));
    });
    return lines.length > 0 ? lines.join('\r\n') + '\r\n' : '';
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
    sendBeacon(url, data) {
      if (arguments.length < 1 || typeof __native.sendBeacon !== 'function') return false;
      let converted;
      try {
        converted = bodyToBytes(data === undefined ? null : data);
      } catch (_e) {
        return false;
      }
      const bytes = converted.bytes || new Uint8Array(0);
      if (bytes.length > 65536) return false;
      try {
        return !!__native.sendBeacon(
          String(url),
          bytesToBase64(bytes),
          converted.contentType || null
        );
      } catch (_e) {
        return false;
      }
    },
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
  windowObj.Window = Window;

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

  windowObj.open = function (url, _target, _features) {
    const target = url === undefined || url === null || String(url) === '' ? 'about:blank' : String(url);
    if (typeof __native.openNewTab === 'function') __native.openNewTab(target);
    return null;
  };

  function CustomElementRegistry() {
    throw new TypeError('Illegal constructor');
  }
  CustomElementRegistry.prototype.define = function (name, ctor, options) {
    if (arguments.length < 2) {
      throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': 2 arguments required, but only " + arguments.length + ' present.');
    }
    const lname = String(name);
    if (!isValidCustomElementName(lname)) {
      throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': \"" + lname + '" is not a valid custom element name', 'SyntaxError');
    }
    if (typeof ctor !== 'function') {
      throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The provided callback is not a constructor.");
    }
    if (options && typeof options === 'object' && options.extends !== undefined && options.extends !== null) {
      throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': customized built-in elements are not supported", 'NotSupportedError');
    }
    if (customElementsRegistry.has(lname)) {
      throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': the name \"" + lname + '" has already been used', 'NotSupportedError');
    }
    if (customElementConstructors.has(ctor)) {
      throw new DOMException("Failed to execute 'define' on 'CustomElementRegistry': this constructor has already been used", 'NotSupportedError');
    }
    if (ctor === HTMLElement || !(ctor.prototype instanceof HTMLElement)) {
      throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': The provided constructor is not a subclass of HTMLElement.");
    }
    let observed = [];
    const rawObserved = ctor.observedAttributes;
    if (rawObserved !== undefined && rawObserved !== null) {
      if (typeof rawObserved[Symbol.iterator] !== 'function') {
        throw new TypeError("Failed to execute 'define' on 'CustomElementRegistry': observedAttributes is not iterable.");
      }
      observed = Array.from(rawObserved).map(function (item) { return String(item); });
    }
    const def = { name: lname, ctor: ctor, observed: observed, options: options || {} };
    customElementsRegistry.set(lname, def);
    customElementConstructors.set(ctor, lname);
    const waiters = whenDefinedWaiters.get(lname);
    if (waiters) {
      whenDefinedWaiters.delete(lname);
      for (let i = 0; i < waiters.length; i++) waiters[i](ctor);
    }
    ensureCustomCandidateMap();
    const candidates = customCandidateMap.get(lname) || [];
    for (let i = 0; i < candidates.length; i++) {
      const id = candidates[i];
      if (nodeKindOf(id) !== 1) continue;
      if (tagLowerOf(id) !== lname) continue;
      if (!isConnectedId(id)) continue;
      if (__native.isDefined && __native.isDefined(id)) continue;
      upgradeElementById(id);
    }
  };
  CustomElementRegistry.prototype.get = function (name) {
    const def = customElementsRegistry.get(String(name));
    return def ? def.ctor : undefined;
  };
  CustomElementRegistry.prototype.whenDefined = function (name) {
    const lname = String(name);
    if (!isValidCustomElementName(lname)) {
      return Promise.reject(new DOMException("Failed to execute 'whenDefined' on 'CustomElementRegistry': \"" + lname + '" is not a valid custom element name', 'SyntaxError'));
    }
    const def = customElementsRegistry.get(lname);
    if (def) return Promise.resolve(def.ctor);
    let waiters = whenDefinedWaiters.get(lname);
    if (!waiters) {
      waiters = [];
      whenDefinedWaiters.set(lname, waiters);
    }
    return new Promise(function (resolve) {
      waiters.push(resolve);
    });
  };
  CustomElementRegistry.prototype.upgrade = function (root) {
    if (!root || typeof root !== 'object' || typeof root.__nodeId !== 'number') {
      throw new TypeError("Failed to execute 'upgrade' on 'CustomElementRegistry': parameter 1 is not of type 'Node'.");
    }
    upgradeSubtree(root.__nodeId);
  };
  const customElementsObj = Object.create(CustomElementRegistry.prototype);

  function DOMParser() {
    if (!(this instanceof DOMParser)) {
      throw new TypeError("Failed to construct 'DOMParser': Please use the 'new' operator.");
    }
  }
  DOMParser.prototype.parseFromString = function (text, type) {
    const input = String(text);
    const mime = String(type === undefined || type === null ? '' : type).toLowerCase();
    if (mime === 'text/html') {
      let docId = -1;
      if (typeof __native.parseHtmlDocument === 'function') {
        docId = Number(__native.parseHtmlDocument(input));
      }
      if (docId < 0) {
        throw new DOMException("Failed to execute 'parseFromString' on 'DOMParser': HTML parsing is not supported", 'NotSupportedError');
      }
      const doc = wrapNode(docId);
      doc.__contentType = 'text/html';
      return doc;
    }
    if (mime === 'text/xml' || mime === 'application/xml' ||
        mime === 'application/xhtml+xml' || mime === 'image/svg+xml') {
      let docId = -1;
      if (typeof __native.parseXmlDocument === 'function') {
        docId = Number(__native.parseXmlDocument(input, mime));
      }
      if (docId < 0) {
        docId = typeof __native.createDocument === 'function' ? Number(__native.createDocument()) : -1;
        if (docId < 0) {
          throw new DOMException("Failed to execute 'parseFromString' on 'DOMParser': XML parsing is not supported", 'NotSupportedError');
        }
        const doc = wrapNode(docId);
        doc.__contentType = mime;
        const error = doc.createElement('parsererror');
        error.textContent = 'XML parsing is not supported';
        doc.appendChild(error);
        return doc;
      }
      const doc = wrapNode(docId);
      doc.__contentType = mime;
      return doc;
    }
    throw new TypeError("Failed to execute 'parseFromString' on 'DOMParser': The provided value '" + String(type) + "' is not a valid enum value of type SupportedType.");
  };

  function cssEscape(value) {
    const s = String(value);
    let out = '';
    for (let i = 0; i < s.length; i++) {
      const code = s.charCodeAt(i);
      const ch = s.charAt(i);
      if (code === 0) {
        out += '\uFFFD';
      } else if ((code >= 0x1 && code <= 0x1f) || code === 0x7f) {
        out += '\\' + code.toString(16) + ' ';
      } else if (i === 0 && code >= 0x30 && code <= 0x39) {
        out += '\\' + code.toString(16) + ' ';
      } else if (i === 1 && code >= 0x30 && code <= 0x39 && s.charCodeAt(0) === 0x2d) {
        out += '\\' + code.toString(16) + ' ';
      } else if (i === 0 && s.length === 1 && code === 0x2d) {
        out += '\\-';
      } else if (code >= 0x80 || code === 0x2d || code === 0x5f ||
                 (code >= 0x30 && code <= 0x39) ||
                 (code >= 0x41 && code <= 0x5a) ||
                 (code >= 0x61 && code <= 0x7a)) {
        out += ch;
      } else {
        out += '\\' + ch;
      }
    }
    return out;
  }

  function cssSupportsOne(property, value) {
    if (typeof __native.cssSupports === 'function') {
      return !!__native.cssSupports(String(property), String(value));
    }
    const prop = String(property).trim();
    const val = String(value).trim();
    return prop !== '' && val !== '';
  }

  const cssObj = {
    escape: cssEscape,
    supports: function (property, value) {
      if (arguments.length === 1 && property && typeof property === 'object') {
        let any = false;
        for (const key in property) {
          if (!Object.prototype.hasOwnProperty.call(property, key)) continue;
          any = true;
          if (!cssSupportsOne(key, property[key])) return false;
        }
        return any;
      }
      return cssSupportsOne(property, value);
    },
  };


  // -------------------------------------------------------------------
  // Cross-frame browsing contexts (ADR-0007 Phase 3)
  // -------------------------------------------------------------------

  function frameCall(frameId, op, args) {
    try {
      const raw = __native.frameOp(Number(frameId) || 0, String(op), JSON.stringify(args || []));
      if (raw === undefined || raw === null || raw === '') return null;
      return JSON.parse(String(raw));
    } catch (_e) {
      return null;
    }
  }

  let cachedLocalFrameId = -1;
  function localFrameId() {
    if (cachedLocalFrameId < 0) {
      const value = frameCall(0, 'currentFrameId', []);
      cachedLocalFrameId = typeof value === 'number' && value >= 0 ? value : 0;
    }
    return cachedLocalFrameId;
  }

  function currentOriginValue() {
    const value = frameCall(0, 'currentOrigin', []);
    if (typeof value === 'string') return value;
    return parseHref(__native.currentUrl()).origin;
  }

  function frameOriginValue(frameId) {
    const value = frameCall(Number(frameId), 'frameOrigin', []);
    return typeof value === 'string' ? value : 'null';
  }

  function sameOriginFrame(frameId) {
    const a = currentOriginValue();
    const b = frameOriginValue(frameId);
    return a !== 'null' && b !== 'null' && a === b;
  }

  function crossOriginError() {
    return new DOMException('Blocked a frame with a different origin from accessing a cross-origin frame.', 'SecurityError');
  }

  const remoteWindowCache = new Map();
  const remoteFramesCache = new Map();
  const remoteDocumentCache = new Map();
  const remoteNodeCache = new Map();
  const remoteLocationCache = new Map();

  function makeRemoteLocation(frameId, crossOrigin) {
    const key = String(frameId);
    if (remoteLocationCache.has(key)) return remoteLocationCache.get(key);
    function frameUrlText() {
      const value = frameCall(frameId, 'frameUrl', []);
      return typeof value === 'string' ? value : 'about:blank';
    }
    function navigateTo(value, replace) {
      frameCall(Number(frameId), 'frameNavigate', [String(value), !!replace]);
    }
    const location = {
      get href() {
        if (crossOrigin) throw crossOriginError();
        return frameUrlText();
      },
      set href(value) {
        navigateTo(value, false);
      },
      get protocol() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).protocol; },
      get host() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).host; },
      get hostname() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).hostname; },
      get port() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).port; },
      get pathname() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).pathname; },
      get search() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).search; },
      get hash() { if (crossOrigin) throw crossOriginError(); return parseHref(frameUrlText()).hash; },
      get origin() { if (crossOrigin) throw crossOriginError(); return frameOriginValue(frameId); },
      assign(url) { navigateTo(url, false); },
      replace(url) { navigateTo(url, true); },
      reload() { frameCall(Number(frameId), 'frameNavigate', [frameUrlText(), true]); },
      toString() {
        if (crossOrigin) throw crossOriginError();
        return frameUrlText();
      },
    };
    remoteLocationCache.set(key, location);
    return location;
  }

  function makeFramesCollection(frameId) {
    const cacheKey = String(frameId);
    if (remoteFramesCache.has(cacheKey)) return remoteFramesCache.get(cacheKey);
    const target = {
      item(index) {
        const children = frameCall(Number(frameId), 'frameChildren', []) || [];
        const i = Number(index) || 0;
        return i >= 0 && i < children.length ? makeWindowProxy(children[i]) : null;
      },
      namedItem(name) {
        const id = frameCall(Number(frameId), 'frameChildByName', [String(name)]);
        return typeof id === 'number' && id >= 0 ? makeWindowProxy(id) : null;
      },
    };
    const proxy = new Proxy(target, {
      get(t, prop, receiver) {
        if (prop === 'length') {
          const children = frameCall(Number(frameId), 'frameChildren', []) || [];
          return children.length;
        }
        if (typeof prop === 'string') {
          const children = frameCall(Number(frameId), 'frameChildren', []) || [];
          const index = Number(prop);
          if (String(index) === prop && index >= 0) {
            return index < children.length ? makeWindowProxy(children[index]) : undefined;
          }
          const named = frameCall(Number(frameId), 'frameChildByName', [prop]);
          if (typeof named === 'number' && named >= 0) return makeWindowProxy(named);
        }
        return Reflect.get(t, prop, receiver);
      },
      has(t, prop) {
        if (prop === 'length') return true;
        if (typeof prop === 'string') {
          const children = frameCall(Number(frameId), 'frameChildren', []) || [];
          const index = Number(prop);
          if (String(index) === prop && index >= 0 && index < children.length) return true;
          const named = frameCall(Number(frameId), 'frameChildByName', [prop]);
          if (typeof named === 'number' && named >= 0) return true;
        }
        return Reflect.has(t, prop);
      },
      ownKeys(t) {
        const children = frameCall(Number(frameId), 'frameChildren', []) || [];
        const keys = [];
        for (let i = 0; i < children.length; i++) keys.push(String(i));
        return keys.concat(Reflect.ownKeys(t));
      },
      getOwnPropertyDescriptor(t, prop) {
        if (typeof prop === 'string') {
          const children = frameCall(Number(frameId), 'frameChildren', []) || [];
          const index = Number(prop);
          if (String(index) === prop && index >= 0 && index < children.length) {
            return { enumerable: true, configurable: true, value: makeWindowProxy(children[index]) };
          }
        }
        return Reflect.getOwnPropertyDescriptor(t, prop);
      },
    });
    remoteFramesCache.set(cacheKey, proxy);
    return proxy;
  }

  function topFrameId(frameId) {
    let current = Number(frameId);
    for (let guard = 0; guard < 64; guard++) {
      const parent = frameCall(current, 'frameParent', []);
      if (typeof parent !== 'number' || parent < 0) break;
      current = parent;
    }
    return current;
  }

  function frameElementFor(frameId) {
    const owner = frameCall(Number(frameId), 'frameOwner', []);
    if (!Array.isArray(owner) || owner.length < 2) return null;
    const parentFrame = Number(owner[0]);
    const ownerNode = Number(owner[1]);
    if (!sameOriginFrame(parentFrame)) return null;
    return remoteNode(parentFrame, ownerNode);
  }

  function makeRemoteHistory(frameId) {
    const isRootReceiver = function (receiver) {
      return receiver === historyObj || receiver === windowObj.history;
    };
    const history = {
      get state() {
        if (isRootReceiver(this)) return historyObj.state;
        const raw = frameCall(frameId, 'frameHistoryState', []);
        if (raw === null || raw === undefined) return null;
        try {
          return JSON.parse(String(raw));
        } catch (_e) {
          return null;
        }
      },
      get length() {
        if (isRootReceiver(this)) return historyObj.length;
        const value = frameCall(frameId, 'frameHistoryLength', []);
        return typeof value === 'number' && value > 0 ? value : 1;
      },
      pushState(state, _title, url) {
        if (isRootReceiver(this)) {
          historyObj.pushState(state, _title, url);
          return;
        }
        frameCall(frameId, 'frameHistoryPushState', [
          historyArgs(state),
          url === undefined || url === null ? null : String(url),
        ]);
      },
      replaceState(state, _title, url) {
        if (isRootReceiver(this)) {
          historyObj.replaceState(state, _title, url);
          return;
        }
        frameCall(frameId, 'frameHistoryReplaceState', [
          historyArgs(state),
          url === undefined || url === null ? null : String(url),
        ]);
      },
      back() {
        if (isRootReceiver(this)) historyObj.back();
      },
      forward() {
        if (isRootReceiver(this)) historyObj.forward();
      },
      go(delta) {
        if (isRootReceiver(this)) historyObj.go(delta);
      },
    };
    return history;
  }

  function makeWindowProxy(frameId) {
    frameId = Number(frameId);
    if (!Number.isFinite(frameId)) return null;
    if (frameId === localFrameId()) return windowObj;
    if (remoteWindowCache.has(frameId)) return remoteWindowCache.get(frameId);
    const target = Object.create(Window.prototype);
    defineHidden(target, '__frameId', frameId, false);
    defineHidden(target, '__remoteWindow', true, false);
    Object.defineProperty(target, 'window', { value: null, enumerable: true, configurable: true, writable: true });
    Object.defineProperty(target, 'self', { value: null, enumerable: true, configurable: true, writable: true });
    Object.defineProperty(target, 'document', {
      enumerable: true, configurable: true,
      get: function () {
        if (!sameOriginFrame(frameId)) throw crossOriginError();
        return remoteNode(frameId, 0);
      },
    });
    Object.defineProperty(target, 'location', {
      enumerable: true, configurable: true,
      get: function () { return makeRemoteLocation(frameId, !sameOriginFrame(frameId)); },
      set: function (value) {
        frameCall(frameId, 'frameNavigate', [String(value), false]);
      },
    });
    Object.defineProperty(target, 'parent', {
      enumerable: true, configurable: true,
      get: function () {
        const parent = frameCall(frameId, 'frameParent', []);
        return typeof parent === 'number' && parent >= 0 ? makeWindowProxy(parent) : target;
      },
    });
    Object.defineProperty(target, 'top', {
      enumerable: true, configurable: true,
      get: function () { return makeWindowProxy(topFrameId(frameId)); },
    });
    Object.defineProperty(target, 'frames', {
      enumerable: true, configurable: true,
      get: function () { return makeFramesCollection(frameId); },
    });
    Object.defineProperty(target, 'length', {
      enumerable: true, configurable: true,
      get: function () {
        const children = frameCall(frameId, 'frameChildren', []) || [];
        return children.length;
      },
    });
    Object.defineProperty(target, 'frameElement', {
      enumerable: true, configurable: true,
      get: function () { return frameElementFor(frameId); },
    });
    Object.defineProperty(target, 'name', {
      enumerable: true, configurable: true,
      get: function () {
        const value = frameCall(frameId, 'frameName', []);
        return typeof value === 'string' ? value : '';
      },
      set: function (_value) {},
    });
    Object.defineProperty(target, 'origin', {
      enumerable: true, configurable: true,
      get: function () { return frameOriginValue(frameId); },
    });
    Object.defineProperty(target, 'history', {
      enumerable: true, configurable: true,
      get: function () {
        if (!sameOriginFrame(frameId)) throw crossOriginError();
        return makeRemoteHistory(frameId);
      },
    });
    Object.defineProperty(target, 'localStorage', {
      enumerable: true, configurable: true,
      get: function () {
        if (!sameOriginFrame(frameId)) throw crossOriginError();
        return localStorageObj;
      },
    });
    Object.defineProperty(target, 'sessionStorage', {
      enumerable: true, configurable: true,
      get: function () {
        if (!sameOriginFrame(frameId)) throw crossOriginError();
        return sessionStorageObj;
      },
    });
    target.closed = false;
    target.postMessage = function (message, targetOrigin) {
      let json;
      try {
        const cloned = structuredCloneFn(message);
        json = JSON.stringify(cloned === undefined ? null : cloned);
      } catch (_e) {
        throw new DOMException('The object could not be cloned.', 'DataCloneError');
      }
      if (json === undefined) json = 'null';
      const origin = arguments.length < 2 ? '/' : String(targetOrigin);
      frameCall(frameId, 'postMessage', [origin, json]);
    };
    target.focus = function () { frameCall(frameId, 'focus', [null]); };
    target.blur = function () {};
    target.close = function () {};
    const proxy = new Proxy(target, {
      get(t, prop, receiver) {
        if (typeof prop === 'string' && prop !== 'then' && !(prop in t)) {
          const children = frameCall(frameId, 'frameChildren', []) || [];
          const index = Number(prop);
          if (String(index) === prop && index >= 0 && index < children.length) {
            return makeWindowProxy(children[index]);
          }
          const named = frameCall(frameId, 'frameChildByName', [prop]);
          if (typeof named === 'number' && named >= 0) return makeWindowProxy(named);
        }
        return Reflect.get(t, prop, receiver);
      },
    });
    target.window = proxy;
    target.self = proxy;
    remoteWindowCache.set(frameId, proxy);
    return proxy;
  }

  function remoteNode(frameId, nodeId) {
    frameId = Number(frameId);
    nodeId = Number(nodeId);
    if (!Number.isFinite(frameId) || !Number.isFinite(nodeId) || nodeId < 0) return null;
    if (frameId === localFrameId()) {
      return nodeId === 0 ? documentObj : wrapNode(nodeId);
    }
    const key = frameId + ':' + nodeId;
    if (remoteNodeCache.has(key)) return remoteNodeCache.get(key);
    const obj = nodeId === 0 ? makeRemoteDocument(frameId) : makeRemoteElement(frameId, nodeId);
    remoteNodeCache.set(key, obj);
    return obj;
  }

  function remoteNodeFromId(frameId, raw) {
    if (typeof raw !== 'number' || raw < 0) return null;
    return remoteNode(frameId, raw);
  }

  function remoteRectObject(values) {
    if (!Array.isArray(values) || values.length < 4) {
      return { x: 0, y: 0, width: 0, height: 0, top: 0, right: 0, bottom: 0, left: 0, toJSON: function () { return {}; } };
    }
    const x = Number(values[0]) || 0;
    const y = Number(values[1]) || 0;
    const width = Number(values[2]) || 0;
    const height = Number(values[3]) || 0;
    const rect = {
      x: x, y: y, width: width, height: height,
      left: x, top: y, right: x + width, bottom: y + height,
      toJSON: function () { return { x: x, y: y, width: width, height: height, left: x, top: y, right: x + width, bottom: y + height }; },
    };
    return rect;
  }

  function makeRemoteClassList(frameId, nodeId) {
    function read() {
      const value = frameCall(frameId, 'getClassList', [nodeId]);
      return typeof value === 'string' ? value.split(/\s+/).filter(Boolean) : [];
    }
    function write(list) {
      frameCall(frameId, 'setClassList', [nodeId, list.join(' ')]);
    }
    const list = {
      add() {
        const cur = read();
        for (let i = 0; i < arguments.length; i++) {
          const token = String(arguments[i]);
          if (token && cur.indexOf(token) < 0) cur.push(token);
        }
        write(cur);
      },
      remove() {
        const cur = read().filter(function (token) {
          for (let i = 0; i < arguments.length; i++) if (String(arguments[i]) === token) return false;
          return true;
        });
        write(cur);
      },
      contains(token) { return read().indexOf(String(token)) >= 0; },
      toggle(token, force) {
        const t = String(token);
        const cur = read();
        const idx = cur.indexOf(t);
        if (force === undefined) {
          if (idx >= 0) { cur.splice(idx, 1); write(cur); return false; }
          cur.push(t); write(cur); return true;
        }
        if (force) { if (idx < 0) { cur.push(t); write(cur); } return true; }
        if (idx >= 0) { cur.splice(idx, 1); write(cur); }
        return false;
      },
      replace(oldToken, newToken) {
        const cur = read();
        const idx = cur.indexOf(String(oldToken));
        if (idx < 0) return false;
        const next = String(newToken);
        if (cur.indexOf(next) < 0) cur[idx] = next; else cur.splice(idx, 1);
        write(cur);
        return true;
      },
      item(index) { const cur = read(); const i = Number(index) || 0; return i >= 0 && i < cur.length ? cur[i] : null; },
      get length() { return read().length; },
      get value() { return read().join(' '); },
      set value(value) { write(String(value).split(/\s+/).filter(Boolean)); },
      toString() { return read().join(' '); },
      forEach(cb, thisArg) { const cur = read(); for (let i = 0; i < cur.length; i++) cb.call(thisArg, cur[i], i, list); },
    };
    return list;
  }

  function makeRemoteStyle(frameId, nodeId) {
    const base = {
      getPropertyValue(name) {
        const value = frameCall(frameId, 'getStyle', [nodeId, String(name)]);
        return typeof value === 'string' ? value : '';
      },
      setProperty(name, value) {
        frameCall(frameId, 'setStyle', [nodeId, String(name), asString(value)]);
      },
      removeProperty(name) {
        const old = base.getPropertyValue(name);
        frameCall(frameId, 'setStyle', [nodeId, String(name), '']);
        return old;
      },
      get cssText() {
        const value = frameCall(frameId, 'getAttribute', [nodeId, 'style']);
        return typeof value === 'string' ? value : '';
      },
      set cssText(value) {
        frameCall(frameId, 'setAttribute', [nodeId, 'style', asString(value)]);
      },
    };
    return new Proxy(base, {
      get(t, prop, receiver) {
        if (typeof prop === 'string' && !(prop in t)) {
          const value = frameCall(frameId, 'getStyle', [nodeId, kebabCase(prop)]);
          return typeof value === 'string' ? value : '';
        }
        return Reflect.get(t, prop, receiver);
      },
      set(t, prop, value) {
        if (typeof prop === 'string' && prop !== 'cssText') {
          frameCall(frameId, 'setStyle', [nodeId, kebabCase(prop), asString(value)]);
          return true;
        }
        t[prop] = value;
        return true;
      },
    });
  }

  function makeRemoteDataset(frameId, nodeId) {
    return new Proxy({}, {
      get(_t, prop) {
        if (typeof prop !== 'string') return undefined;
        const value = frameCall(frameId, 'getAttribute', [nodeId, dataAttr(prop)]);
        return typeof value === 'string' ? value : undefined;
      },
      set(_t, prop, value) {
        if (typeof prop !== 'string') return true;
        frameCall(frameId, 'setAttribute', [nodeId, dataAttr(prop), asString(value)]);
        return true;
      },
      deleteProperty(_t, prop) {
        if (typeof prop === 'string') frameCall(frameId, 'removeAttribute', [nodeId, dataAttr(prop)]);
        return true;
      },
      has(_t, prop) {
        if (typeof prop !== 'string') return false;
        return frameCall(frameId, 'getAttribute', [nodeId, dataAttr(prop)]) !== null;
      },
    });
  }

  function makeRemoteComputedStyle(frameId, nodeId) {
    const base = {
      getPropertyValue(name) {
        const value = frameCall(frameId, 'computedStyle', [nodeId, String(name)]);
        return typeof value === 'string' ? value : '';
      },
    };
    return new Proxy(base, {
      get(t, prop, receiver) {
        if (typeof prop === 'string' && !(prop in t)) {
          const value = frameCall(frameId, 'computedStyle', [nodeId, kebabCase(prop)]);
          return typeof value === 'string' ? value : '';
        }
        return Reflect.get(t, prop, receiver);
      },
    });
  }

  function makeRemoteElement(frameId, nodeId) {
    function attr(name) {
      const value = frameCall(frameId, 'getAttribute', [nodeId, name]);
      return typeof value === 'string' ? value : null;
    }
    function setAttr(name, value) {
      frameCall(frameId, 'setAttribute', [nodeId, name, asString(value)]);
    }
    function removeAttr(name) {
      frameCall(frameId, 'removeAttribute', [nodeId, name]);
    }
    function childRemoteNodes() {
      const ids = frameCall(frameId, 'childNodes', [nodeId]) || [];
      const out = [];
      for (let i = 0; i < ids.length; i++) {
        const child = remoteNodeFromId(frameId, ids[i]);
        if (child) out.push(child);
      }
      return out;
    }
    function tagNameText() {
      const value = frameCall(frameId, 'tagName', [nodeId]);
      return typeof value === 'string' ? value.toUpperCase() : null;
    }
    const el = {
      __remote: true,
      __frameId: frameId,
      __nodeId: nodeId,
      get nodeType() { return Number(frameCall(frameId, 'nodeKind', [nodeId])) || 1; },
      get tagName() { return this.nodeType === 1 ? tagNameText() : null; },
      get nodeName() {
        const kind = this.nodeType;
        if (kind === 1) return tagNameText() || '#text';
        if (kind === 3) return '#text';
        if (kind === 8) return '#comment';
        if (kind === 9) return '#document';
        if (kind === 10) return '#document-type';
        if (kind === 11) return '#document-fragment';
        return '#text';
      },
      get localName() {
        if (this.nodeType !== 1) return null;
        const value = frameCall(frameId, 'tagName', [nodeId]);
        return typeof value === 'string' ? value : null;
      },
      get namespaceURI() {
        if (this.nodeType !== 1) return null;
        const value = frameCall(frameId, 'namespaceURI', [nodeId]);
        if (typeof value === 'string') return value === '' ? null : value;
        return 'http://www.w3.org/1999/xhtml';
      },
      get prefix() { return null; },
      get ownerDocument() {
        if (this.nodeType === 9) return null;
        return remoteNode(frameId, 0);
      },
      get parentNode() {
        const parent = frameCall(frameId, 'parentNode', [nodeId]);
        return typeof parent === 'number' && parent >= 0 ? remoteNode(frameId, parent) : null;
      },
      get parentElement() {
        const p = this.parentNode;
        return p && p.nodeType === 1 ? p : null;
      },
      get childNodes() {
        return makeNodeList(childRemoteNodes());
      },
      get children() {
        return makeHTMLCollection(childRemoteNodes().filter(function (n) { return n && n.nodeType === 1; }));
      },
      get childElementCount() { return this.children.length; },
      get firstChild() { const kids = childRemoteNodes(); return kids.length ? kids[0] : null; },
      get lastChild() { const kids = childRemoteNodes(); return kids.length ? kids[kids.length - 1] : null; },
      get firstElementChild() { return this.children.length ? this.children[0] : null; },
      get lastElementChild() { const c = this.children; return c.length ? c[c.length - 1] : null; },
      get nextSibling() {
        const id = frameCall(frameId, 'nextSibling', [nodeId]);
        return typeof id === 'number' && id >= 0 ? remoteNode(frameId, id) : null;
      },
      get previousSibling() {
        const id = frameCall(frameId, 'previousSibling', [nodeId]);
        return typeof id === 'number' && id >= 0 ? remoteNode(frameId, id) : null;
      },
      get nextElementSibling() {
        let cur = this.nextSibling;
        for (let guard = 0; cur && guard < 100000; guard++) {
          if (cur.nodeType === 1) return cur;
          cur = cur.nextSibling;
        }
        return null;
      },
      get previousElementSibling() {
        let cur = this.previousSibling;
        for (let guard = 0; cur && guard < 100000; guard++) {
          if (cur.nodeType === 1) return cur;
          cur = cur.previousSibling;
        }
        return null;
      },
      get isConnected() { return !!frameCall(frameId, 'isConnected', [nodeId]); },
      get textContent() {
        const value = frameCall(frameId, 'textContent', [nodeId]);
        return value === null || value === undefined ? '' : String(value);
      },
      set textContent(value) {
        frameCall(frameId, 'setTextContent', [nodeId, asString(value)]);
      },
      get innerText() { return this.textContent; },
      set innerText(value) { this.textContent = value; },
      get innerHTML() {
        const value = frameCall(frameId, 'innerHTML', [nodeId]);
        return typeof value === 'string' ? value : '';
      },
      set innerHTML(value) {
        frameCall(frameId, 'setInnerHTML', [nodeId, asString(value)]);
      },
      get outerHTML() {
        const value = frameCall(frameId, 'outerHTML', [nodeId]);
        return typeof value === 'string' ? value : '';
      },
      get nodeValue() {
        const kind = this.nodeType;
        return (kind === 1 || kind === 9 || kind === 11 || kind === 10) ? null : this.textContent;
      },
      set nodeValue(value) {
        const kind = this.nodeType;
        if (kind === 3 || kind === 4 || kind === 7 || kind === 8) this.textContent = value;
      },
      get id() { return attr('id') || ''; },
      set id(value) { setAttr('id', value); },
      get className() { return attr('class') || ''; },
      set className(value) { setAttr('class', value); },
      get classList() { return makeRemoteClassList(frameId, nodeId); },
      get style() { return makeRemoteStyle(frameId, nodeId); },
      get dataset() { return makeRemoteDataset(frameId, nodeId); },
      get title() { return attr('title') || ''; },
      set title(value) { setAttr('title', value); },
      get name() { return attr('name') || ''; },
      set name(value) { setAttr('name', value); },
      get src() { return attr('src') || ''; },
      set src(value) { setAttr('src', value); },
      get href() { return attr('href') || ''; },
      set href(value) { setAttr('href', value); },
      get type() { return attr('type') || ''; },
      set type(value) { setAttr('type', value); },
      get placeholder() { return attr('placeholder') || ''; },
      set placeholder(value) { setAttr('placeholder', value); },
      get disabled() { return attr('disabled') !== null; },
      set disabled(value) { if (value) setAttr('disabled', ''); else removeAttr('disabled'); },
      get hidden() { return attr('hidden') !== null; },
      set hidden(value) { if (value) setAttr('hidden', ''); else removeAttr('hidden'); },
      get contentWindow() {
        const tag = tagNameText();
        if (tag !== 'IFRAME' && tag !== 'FRAME') return undefined;
        const child = frameCall(frameId, 'frameForOwner', [nodeId]);
        return typeof child === 'number' && child >= 0 ? makeWindowProxy(child) : null;
      },
      get contentDocument() {
        const tag = tagNameText();
        if (tag !== 'IFRAME' && tag !== 'FRAME') return undefined;
        const child = frameCall(frameId, 'frameForOwner', [nodeId]);
        if (typeof child !== 'number' || child < 0) return null;
        if (!sameOriginFrame(child)) return null;
        return remoteNode(child, 0);
      },
      get value() {
        const value = frameCall(frameId, 'getValue', [nodeId]);
        return value === null || value === undefined ? '' : String(value);
      },
      set value(value) { frameCall(frameId, 'setValue', [nodeId, asString(value)]); },
      get checked() { return !!frameCall(frameId, 'getChecked', [nodeId]); },
      set checked(value) { frameCall(frameId, 'setChecked', [nodeId, !!value]); },
      getAttribute(name) {
        const value = frameCall(frameId, 'getAttribute', [nodeId, String(name)]);
        return value === null || value === undefined ? null : String(value);
      },
      setAttribute(name, value) {
        frameCall(frameId, 'setAttribute', [nodeId, String(name), asString(value)]);
      },
      removeAttribute(name) {
        frameCall(frameId, 'removeAttribute', [nodeId, String(name)]);
      },
      hasAttribute(name) {
        return frameCall(frameId, 'getAttribute', [nodeId, String(name)]) !== null;
      },
      getAttributeNames() {
        const names = frameCall(frameId, 'getAttributeNames', [nodeId]);
        return Array.isArray(names) ? names.map(String) : [];
      },
      appendChild(child) {
        if (!child || typeof child.__nodeId !== 'number') throw new TypeError('The provided value is not a Node');
        if (child.__frameId !== frameId) throw new DOMException('The node is from a different document.', 'WrongDocumentError');
        if (child.nodeType === 11) {
          const items = child.childNodes.slice();
          for (let i = 0; i < items.length; i++) this.appendChild(items[i]);
          return child;
        }
        frameCall(frameId, 'appendChild', [nodeId, child.__nodeId]);
        return child;
      },
      insertBefore(child, reference) {
        if (!child || typeof child.__nodeId !== 'number') throw new TypeError('The provided value is not a Node');
        if (child.__frameId !== frameId) throw new DOMException('The node is from a different document.', 'WrongDocumentError');
        const ref = reference && typeof reference.__nodeId === 'number' ? reference.__nodeId : null;
        frameCall(frameId, 'insertBefore', [nodeId, child.__nodeId, ref]);
        return child;
      },
      removeChild(child) {
        if (!child || typeof child.__nodeId !== 'number') throw new TypeError('The provided value is not a Node');
        if (child.__frameId !== frameId) throw new DOMException('The node is from a different document.', 'WrongDocumentError');
        frameCall(frameId, 'removeChild', [nodeId, child.__nodeId]);
        return child;
      },
      remove() {
        frameCall(frameId, 'removeNode', [nodeId]);
      },
      replaceChildren() {
        const kids = childRemoteNodes();
        for (let i = 0; i < kids.length; i++) frameCall(frameId, 'removeChild', [nodeId, kids[i].__nodeId]);
        for (let i = 0; i < arguments.length; i++) this.appendChild(arguments[i]);
      },
      querySelector(selector) {
        return remoteNodeFromId(frameId, frameCall(frameId, 'querySelectorIn', [nodeId, String(selector)]));
      },
      querySelectorAll(selector) {
        const ids = frameCall(frameId, 'querySelectorAllIn', [nodeId, String(selector)]) || [];
        const out = [];
        for (let i = 0; i < ids.length; i++) {
          const node = remoteNodeFromId(frameId, ids[i]);
          if (node) out.push(node);
        }
        return makeNodeList(out);
      },
      getElementsByTagName(tag) {
        const ids = frameCall(frameId, 'getElementsByTagNameIn', [nodeId, String(tag)]) || [];
        const out = [];
        for (let i = 0; i < ids.length; i++) {
          const node = remoteNodeFromId(frameId, ids[i]);
          if (node) out.push(node);
        }
        return makeHTMLCollection(out);
      },
      getElementsByClassName(cls) {
        const ids = frameCall(frameId, 'getElementsByClassNameIn', [nodeId, String(cls)]) || [];
        const out = [];
        for (let i = 0; i < ids.length; i++) {
          const node = remoteNodeFromId(frameId, ids[i]);
          if (node) out.push(node);
        }
        return makeHTMLCollection(out);
      },
      matches(selector) {
        return !!frameCall(frameId, 'matchesSelector', [nodeId, String(selector)]);
      },
      closest(selector) {
        let cur = this;
        for (let guard = 0; cur && cur.nodeType === 1 && guard < 100000; guard++) {
          if (cur.matches(selector)) return cur;
          cur = cur.parentElement;
        }
        return null;
      },
      contains(other) {
        if (!other || typeof other.__nodeId !== 'number') return false;
        if (other === this) return true;
        let cur = other.parentNode;
        for (let guard = 0; cur && guard < 100000; guard++) {
          if (cur === this) return true;
          cur = cur.parentNode;
        }
        return false;
      },
      getBoundingClientRect() {
        return remoteRectObject(frameCall(frameId, 'nodeRectViewport', [nodeId]));
      },
      getClientRects() {
        const rects = frameCall(frameId, 'nodeClientRectsViewport', [nodeId]) || [];
        const out = [];
        for (let i = 0; i < rects.length; i++) out.push(remoteRectObject(rects[i]));
        return out;
      },
      get offsetWidth() { return Math.round(this.getBoundingClientRect().width); },
      get offsetHeight() { return Math.round(this.getBoundingClientRect().height); },
      get clientWidth() { return Math.round(this.getBoundingClientRect().width); },
      get clientHeight() { return Math.round(this.getBoundingClientRect().height); },
      get scrollLeft() {
        const raw = frameCall(frameId, 'elementScrollOffset', [nodeId]);
        return raw && raw.length >= 2 ? Number(raw[0]) || 0 : 0;
      },
      set scrollLeft(value) {
        frameCall(frameId, 'elementScrollTo', [nodeId, Number(value) || 0, null]);
      },
      get scrollTop() {
        const raw = frameCall(frameId, 'elementScrollOffset', [nodeId]);
        return raw && raw.length >= 2 ? Number(raw[1]) || 0 : 0;
      },
      set scrollTop(value) {
        frameCall(frameId, 'elementScrollTo', [nodeId, null, Number(value) || 0]);
      },
      scrollTo(leftOrOptions, topValue) {
        let left;
        let top;
        if (arguments.length >= 2 && (typeof leftOrOptions !== 'object' || leftOrOptions === null)) {
          left = Number(leftOrOptions);
          top = Number(topValue);
        } else if (leftOrOptions && typeof leftOrOptions === 'object') {
          if (leftOrOptions.left !== undefined) left = Number(leftOrOptions.left);
          if (leftOrOptions.top !== undefined) top = Number(leftOrOptions.top);
        }
        frameCall(frameId, 'elementScrollTo', [
          nodeId,
          left !== undefined && isFinite(left) ? left : null,
          top !== undefined && isFinite(top) ? top : null,
        ]);
      },
      scrollBy(leftOrOptions, topValue) {
        let dx;
        let dy;
        if (arguments.length >= 2 && (typeof leftOrOptions !== 'object' || leftOrOptions === null)) {
          dx = Number(leftOrOptions);
          dy = Number(topValue);
        } else if (leftOrOptions && typeof leftOrOptions === 'object') {
          if (leftOrOptions.left !== undefined) dx = Number(leftOrOptions.left);
          if (leftOrOptions.top !== undefined) dy = Number(leftOrOptions.top);
        }
        frameCall(frameId, 'elementScrollBy', [
          nodeId,
          dx !== undefined && isFinite(dx) ? dx : 0,
          dy !== undefined && isFinite(dy) ? dy : 0,
        ]);
      },
      scroll(leftOrOptions, topValue) {
        return this.scrollTo(leftOrOptions, topValue);
      },
      focus() { frameCall(frameId, 'focus', [nodeId]); },
      blur() { frameCall(frameId, 'focus', [null]); },
      scrollIntoView(options) {
        const align = scrollIntoViewAlignment(options);
        frameCall(frameId, 'scrollIntoView', [nodeId, align.block, align.inline]);
      },
      click() {
        frameCall(frameId, 'focus', [nodeId]);
      },
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent() { return true; },
      get defaultView() { return null; },
    };
    if (nodeId === 0) return el;
    return el;
  }

  function makeRemoteDocument(frameId) {
    if (remoteDocumentCache.has(frameId)) return remoteDocumentCache.get(frameId);
    function docNode() { return remoteNode(frameId, 0); }
    function queryRoot(selector) {
      return remoteNodeFromId(frameId, frameCall(frameId, 'querySelectorIn', [0, String(selector)]));
    }
    function queryAllRoot(selector) {
      const ids = frameCall(frameId, 'querySelectorAllIn', [0, String(selector)]) || [];
      const out = [];
      for (let i = 0; i < ids.length; i++) {
        const node = remoteNodeFromId(frameId, ids[i]);
        if (node) out.push(node);
      }
      return out;
    }
    function elementsByTag(tag) {
      const ids = frameCall(frameId, 'getElementsByTagNameIn', [0, String(tag)]) || [];
      const out = [];
      for (let i = 0; i < ids.length; i++) {
        const node = remoteNodeFromId(frameId, ids[i]);
        if (node) out.push(node);
      }
      return makeHTMLCollection(out);
    }
    function elementsByClass(cls) {
      const ids = frameCall(frameId, 'getElementsByClassNameIn', [0, String(cls)]) || [];
      const out = [];
      for (let i = 0; i < ids.length; i++) {
        const node = remoteNodeFromId(frameId, ids[i]);
        if (node) out.push(node);
      }
      return makeHTMLCollection(out);
    }
    function urlText() {
      const value = frameCall(frameId, 'frameUrl', []);
      return typeof value === 'string' ? value : 'about:blank';
    }
    const doc = {
      __remote: true,
      __frameId: frameId,
      __nodeId: 0,
      get nodeType() { return 9; },
      get nodeName() { return '#document'; },
      get nodeValue() { return null; },
      get ownerDocument() { return null; },
      get parentNode() { return null; },
      get parentElement() { return null; },
      get childNodes() {
        const ids = frameCall(frameId, 'childNodes', [0]) || [];
        const out = [];
        for (let i = 0; i < ids.length; i++) {
          const node = remoteNodeFromId(frameId, ids[i]);
          if (node) out.push(node);
        }
        return makeNodeList(out);
      },
      get children() {
        return makeHTMLCollection(this.childNodes.filter(function (n) { return n && n.nodeType === 1; }));
      },
      get firstChild() { return this.childNodes.length ? this.childNodes[0] : null; },
      get lastChild() { const c = this.childNodes; return c.length ? c[c.length - 1] : null; },
      get firstElementChild() { return this.children.length ? this.children[0] : null; },
      get lastElementChild() { const c = this.children; return c.length ? c[c.length - 1] : null; },
      get documentElement() { return queryRoot('html'); },
      get head() { return queryRoot('head'); },
      get body() { return queryRoot('body'); },
      get title() {
        const value = frameCall(frameId, 'frameTitle', []);
        return typeof value === 'string' ? value : '';
      },
      set title(value) {
        frameCall(frameId, 'setFrameTitle', [String(value)]);
      },
      get URL() { return urlText(); },
      get documentURI() { return urlText(); },
      get baseURI() {
        const base = queryRoot('base[href]');
        if (base) {
          const href = base.getAttribute('href');
          if (href) {
            try { return new URL(href, urlText()).href; } catch (_e) {}
          }
        }
        return urlText();
      },
      get referrer() { return ''; },
      get readyState() { return 'complete'; },
      get defaultView() { return makeWindowProxy(frameId); },
      get location() { return makeRemoteLocation(frameId, !sameOriginFrame(frameId)); },
      set location(value) { frameCall(frameId, 'frameNavigate', [String(value), false]); },
      get activeElement() {
        const id = frameCall(frameId, 'activeElement', []);
        return typeof id === 'number' && id >= 0 ? remoteNode(frameId, id) : this.body;
      },
      get cookie() {
        if (!sameOriginFrame(frameId)) throw crossOriginError();
        const value = frameCall(frameId, 'frameCookie', []);
        return typeof value === 'string' ? value : '';
      },
      set cookie(value) {
        if (!sameOriginFrame(frameId)) throw crossOriginError();
        frameCall(frameId, 'setFrameCookie', [String(value)]);
      },
      get domain() {
        try { return new URL(this.URL).hostname || null; } catch (_e) { return null; }
      },
      get scripts() { return this.getElementsByTagName('script'); },
      get forms() { return this.getElementsByTagName('form'); },
      get images() { return this.getElementsByTagName('img'); },
      get links() { return this.querySelectorAll('a[href], area[href]'); },
      get compatMode() { return 'CSS1Compat'; },
      get characterSet() { return 'UTF-8'; },
      get charset() { return 'UTF-8'; },
      get contentType() { return 'text/html'; },
      get visibilityState() { return 'visible'; },
      get hidden() { return false; },
      get styleSheets() { return []; },
      get adoptedStyleSheets() { return []; },
      hasFocus() { return false; },
      getElementById(id) {
        if (id === undefined || id === null) return null;
        return remoteNodeFromId(frameId, frameCall(frameId, 'getElementByIdIn', [0, String(id)]));
      },
      querySelector(selector) { return queryRoot(selector); },
      querySelectorAll(selector) { return makeNodeList(queryAllRoot(selector)); },
      getElementsByTagName(tag) { return elementsByTag(tag); },
      getElementsByClassName(cls) { return elementsByClass(cls); },
      getElementsByName(name) {
        const want = String(name);
        return makeNodeList(queryAllRoot('[name]').filter(function (el) { return el.getAttribute('name') === want; }));
      },
      createElement(tag) {
        const id = frameCall(frameId, 'createElement', [String(tag)]);
        return remoteNodeFromId(frameId, id);
      },
      createElementNS(namespace, tag) {
        const id = frameCall(frameId, 'createElementNS', [String(tag), namespace === null || namespace === undefined ? '' : String(namespace)]);
        return remoteNodeFromId(frameId, id);
      },
      createTextNode(text) {
        const id = frameCall(frameId, 'createTextNode', [asString(text)]);
        return remoteNodeFromId(frameId, id);
      },
      createComment(text) {
        const id = frameCall(frameId, 'createComment', [asString(text)]);
        return remoteNodeFromId(frameId, id);
      },
      createDocumentFragment() {
        const id = frameCall(frameId, 'createFragment', []);
        return remoteNodeFromId(frameId, id);
      },
      createEvent() { return new Event(''); },
      appendChild(child) {
        if (!child || typeof child.__nodeId !== 'number') throw new TypeError('The provided value is not a Node');
        frameCall(frameId, 'appendChild', [0, child.__nodeId]);
        return child;
      },
      insertBefore(child, reference) {
        const ref = reference && typeof reference.__nodeId === 'number' ? reference.__nodeId : null;
        frameCall(frameId, 'insertBefore', [0, child.__nodeId, ref]);
        return child;
      },
      removeChild(child) {
        frameCall(frameId, 'removeChild', [0, child.__nodeId]);
        return child;
      },
      contains(other) {
        return !!(other && other.__frameId === frameId);
      },
      getSelection() { return getSelectionInternal(); },
      addEventListener() {},
      removeEventListener() {},
      dispatchEvent() { return true; },
    };
    remoteDocumentCache.set(frameId, doc);
    return doc;
  }

  function frameElementChildId(el) {
    if (!el || typeof el.__nodeId !== 'number' || el.__nodeId < 0) return -1;
    const tag = tagLowerOf(el.__nodeId);
    if (tag !== 'iframe' && tag !== 'frame') return -1;
    const id = frameCall(localFrameId(), 'frameForOwner', [el.__nodeId]);
    return typeof id === 'number' ? id : -1;
  }

  Object.defineProperty(HTMLElement.prototype, 'contentWindow', {
    enumerable: true, configurable: true,
    get: function () {
      const tag = tagLowerOf(nodeIdOf(this));
      if (tag !== 'iframe' && tag !== 'frame') return undefined;
      const child = frameElementChildId(this);
      return child >= 0 ? makeWindowProxy(child) : null;
    },
  });
  Object.defineProperty(HTMLElement.prototype, 'contentDocument', {
    enumerable: true, configurable: true,
    get: function () {
      const tag = tagLowerOf(nodeIdOf(this));
      if (tag !== 'iframe' && tag !== 'frame') return undefined;
      const child = frameElementChildId(this);
      if (child < 0) return null;
      if (!sameOriginFrame(child)) return null;
      return remoteNode(child, 0);
    },
  });

  function localPostMessage(message, targetOrigin) {
    let json;
    try {
      const cloned = structuredCloneFn(message);
      json = JSON.stringify(cloned === undefined ? null : cloned);
    } catch (_e) {
      throw new DOMException('The object could not be cloned.', 'DataCloneError');
    }
    if (json === undefined) json = 'null';
    const origin = arguments.length < 2 ? '/' : String(targetOrigin);
    const self = localFrameId();
    frameCall(self, 'postMessage', [origin, json]);
  }

  windowObj.window = windowObj;
  windowObj.self = windowObj;
  windowObj.document = documentObj;
  windowObj.console = consoleObj;
  windowObj.postMessage = localPostMessage;
  Object.defineProperty(windowObj, 'parent', {
    enumerable: true, configurable: true,
    get: function () {
      const current = localFrameId();
      if (current === 0) return windowObj;
      const parent = frameCall(current, 'frameParent', []);
      return typeof parent === 'number' && parent >= 0 ? makeWindowProxy(parent) : windowObj;
    },
  });
  Object.defineProperty(windowObj, 'top', {
    enumerable: true, configurable: true,
    get: function () { return makeWindowProxy(topFrameId(localFrameId())); },
  });
  Object.defineProperty(windowObj, 'frames', {
    enumerable: true, configurable: true,
    get: function () { return makeFramesCollection(localFrameId()); },
  });
  Object.defineProperty(windowObj, 'length', {
    enumerable: true, configurable: true,
    get: function () {
      const children = frameCall(localFrameId(), 'frameChildren', []) || [];
      return children.length;
    },
  });
  Object.defineProperty(windowObj, 'frameElement', {
    enumerable: true, configurable: true,
    get: function () { return frameElementFor(localFrameId()); },
  });
  Object.defineProperty(windowObj, 'name', {
    enumerable: true, configurable: true,
    get: function () {
      const value = frameCall(localFrameId(), 'frameName', []);
      return typeof value === 'string' ? value : '';
    },
    set: function (_value) {},
  });
  Object.defineProperty(windowObj, 'origin', {
    enumerable: true, configurable: true,
    get: function () { return currentOriginValue(); },
  });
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
  windowObj.reportError = reportErrorFn;
  windowObj.structuredClone = structuredCloneFn;
  defineHidden(windowObj, '__browser_rejection_tracker', browserRejectionTracker, false);
  windowObj.addEventListener = windowAddEventListener;
  windowObj.removeEventListener = windowRemoveEventListener;
  windowObj.addEventListener('keydown', function (event) {
    const key = String(event.key || '');
    const code = String(event.code || '');
    if (key !== 'Escape' && code !== 'Escape') return;
    const dialogs = documentObj.querySelectorAll('dialog[open]');
    let top = null;
    for (let i = 0; i < dialogs.length; i++) {
      if (dialogs[i].__modal === true) top = dialogs[i];
    }
    if (!top) return;
    const cancel = new Event('cancel', { bubbles: false, cancelable: true });
    cancel.isTrusted = true;
    if (!dispatchEventObject(top, cancel, true)) {
      top.close('');
    }
    if (event.cancelable) event.preventDefault();
  });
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

  // Minimal Intl surface: QuickJS has no ICU Intl. YouTube and other sites
  // feature-detect Intl but call NumberFormat/DateTimeFormat helpers; keep
  // spec-shaped constructors so formatting does not throw.
  if (typeof windowObj.Intl === 'undefined') {
    const IntlShim = {};
    function supportedLocalesOf(list) {
      const out = [];
      if (list && typeof list.length === 'number') {
        for (let i = 0; i < list.length; i++) {
          if (typeof list[i] === 'string' && list[i] !== '') out.push(list[i]);
        }
      } else if (typeof list === 'string' && list !== '') {
        out.push(list);
      }
      return out;
    }
    IntlShim.NumberFormat = function NumberFormat(_locales, options) {
      if (!(this instanceof IntlShim.NumberFormat)) {
        return new IntlShim.NumberFormat(_locales, options);
      }
      const opts = options && typeof options === 'object' ? options : {};
      this._minInt = Math.max(1, Math.min(21, Number(opts.minimumIntegerDigits) || 1));
      this._minFrac = Math.max(0, Math.min(20, Number(opts.minimumFractionDigits) || 0));
      this._maxFrac = Math.max(this._minFrac, Math.min(20, opts.maximumFractionDigits === undefined ? Math.max(3, this._minFrac) : Number(opts.maximumFractionDigits) || 0));
      this._useGrouping = opts.useGrouping !== false;
      this._locale = 'en-US';
    };
    IntlShim.NumberFormat.prototype.format = function (value) {
      const n = Number(value);
      if (!isFinite(n)) return String(n);
      const negative = n < 0;
      let abs = Math.abs(n);
      let text = abs.toFixed(this._maxFrac);
      if (this._maxFrac > this._minFrac && text.indexOf('.') >= 0) {
        while (text.length > 0 && text.charAt(text.length - 1) === '0') text = text.slice(0, -1);
        if (text.charAt(text.length - 1) === '.') text = text.slice(0, -1);
      }
      const parts = text.split('.');
      let intPart = parts[0];
      while (intPart.length < this._minInt) intPart = '0' + intPart;
      if (this._useGrouping) intPart = intPart.replace(/\B(?=(\d{3})+(?!\d))/g, ',');
      let frac = parts.length > 1 ? parts[1] : '';
      while (frac.length < this._minFrac) frac += '0';
      return (negative ? '-' : '') + intPart + (frac ? '.' + frac : '');
    };
    IntlShim.NumberFormat.prototype.formatToParts = function (value) {
      const text = this.format(value);
      return [{ type: 'literal', value: text }];
    };
    IntlShim.NumberFormat.prototype.resolvedOptions = function () {
      return {
        locale: this._locale,
        numberingSystem: 'latn',
        minimumIntegerDigits: this._minInt,
        minimumFractionDigits: this._minFrac,
        maximumFractionDigits: this._maxFrac,
        useGrouping: this._useGrouping,
      };
    };
    IntlShim.NumberFormat.supportedLocalesOf = supportedLocalesOf;

    IntlShim.DateTimeFormat = function DateTimeFormat(_locales, options) {
      if (!(this instanceof IntlShim.DateTimeFormat)) {
        return new IntlShim.DateTimeFormat(_locales, options);
      }
      this._options = options && typeof options === 'object' ? options : {};
      this._locale = 'en-US';
      this._timeZone = 'UTC';
    };
    IntlShim.DateTimeFormat.prototype.format = function (date) {
      const d = date === undefined ? new Date() : new Date(date);
      return isNaN(d.getTime()) ? 'Invalid Date' : d.toISOString();
    };
    IntlShim.DateTimeFormat.prototype.formatToParts = function (date) {
      return [{ type: 'literal', value: this.format(date) }];
    };
    IntlShim.DateTimeFormat.prototype.resolvedOptions = function () {
      return { locale: this._locale, timeZone: this._timeZone, calendar: 'gregory', numberingSystem: 'latn' };
    };
    IntlShim.DateTimeFormat.supportedLocalesOf = supportedLocalesOf;

    IntlShim.Segmenter = function Segmenter(_locales, options) {
      if (!(this instanceof IntlShim.Segmenter)) {
        return new IntlShim.Segmenter(_locales, options);
      }
      this._granularity = options && typeof options === 'object' && options.granularity
        ? String(options.granularity)
        : 'grapheme';
    };
    IntlShim.Segmenter.prototype.segment = function (input) {
      const text = String(input);
      const out = [];
      for (let i = 0; i < text.length; i++) {
        out.push({
          segment: text[i],
          index: i,
          input: text,
          isWordLike: /\w/.test(text[i]),
        });
      }
      return out;
    };
    IntlShim.Segmenter.supportedLocalesOf = supportedLocalesOf;
    windowObj.Intl = IntlShim;
  }

  windowObj.customElements = customElementsObj;
  windowObj.CustomElementRegistry = CustomElementRegistry;
  windowObj.DOMParser = DOMParser;
  windowObj.CSS = cssObj;
  windowObj.CSSStyleSheet = CSSStyleSheet;
  windowObj.Event = Event;
  windowObj.CustomEvent = CustomEvent;
  windowObj.UIEvent = UIEvent;
  windowObj.MouseEvent = MouseEvent;
  windowObj.KeyboardEvent = KeyboardEvent;
  windowObj.FocusEvent = FocusEvent;
  windowObj.PointerEvent = PointerEvent;
  windowObj.WheelEvent = WheelEvent;
  windowObj.InputEvent = InputEvent;
  windowObj.ClipboardEvent = ClipboardEvent;
  windowObj.DragEvent = DragEvent;
  windowObj.TouchEvent = TouchEvent;
  windowObj.AnimationEvent = AnimationEvent;
  windowObj.Animation = Animation;
  windowObj.KeyframeEffect = KeyframeEffect;
  windowObj.TransitionEvent = TransitionEvent;
  windowObj.SubmitEvent = SubmitEvent;
  windowObj.PopStateEvent = PopStateEvent;
  windowObj.HashChangeEvent = HashChangeEvent;
  windowObj.StorageEvent = StorageEvent;
  windowObj.BeforeUnloadEvent = BeforeUnloadEvent;
  windowObj.PageTransitionEvent = PageTransitionEvent;
  windowObj.MediaQueryListEvent = MediaQueryListEvent;
  windowObj.SecurityPolicyViolationEvent = SecurityPolicyViolationEvent;
  windowObj.ErrorEvent = ErrorEvent;
  windowObj.PromiseRejectionEvent = PromiseRejectionEvent;
  windowObj.MessageEvent = MessageEvent;
  windowObj.ProgressEvent = ProgressEvent;
  windowObj.EventTarget = EventTarget;
  windowObj.DOMException = DOMException;
  windowObj.MediaError = MediaError;
  windowObj.Range = Range;
  windowObj.Selection = Selection;
  windowObj.NodeFilter = NodeFilter;
  windowObj.NodeIterator = NodeIterator;
  windowObj.TreeWalker = TreeWalker;
  windowObj.MutationObserver = MutationObserver;
  windowObj.ResizeObserver = ResizeObserver;
  windowObj.ResizeObserverEntry = ResizeObserverEntry;
  windowObj.IntersectionObserver = IntersectionObserver;
  windowObj.IntersectionObserverEntry = IntersectionObserverEntry;
  windowObj.DOMRect = DOMRect;
  windowObj.DOMRectReadOnly = DOMRectReadOnly;
  windowObj.CanvasRenderingContext2D = CanvasRenderingContext2D;
  windowObj.CanvasGradient = CanvasGradient;
  windowObj.ImageData = ImageData;
  windowObj.Node = Node;
  windowObj.NodeList = NodeList;
  windowObj.HTMLCollection = HTMLCollection;
  windowObj.Element = Element;
  windowObj.HTMLElement = HTMLElement;
  windowObj.CharacterData = CharacterData;
  windowObj.Text = Text;
  windowObj.Comment = Comment;
  windowObj.CDATASection = CDATASection;
  windowObj.ProcessingInstruction = ProcessingInstruction;
  windowObj.Document = Document;
  windowObj.DocumentType = DocumentType;
  windowObj.Attr = Attr;
  windowObj.DocumentFragment = DocumentFragment;
  windowObj.ShadowRoot = ShadowRoot;
  windowObj.Image = Image;
  windowObj.Audio = Audio;
  windowObj.Option = Option;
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
  windowObj.MediaSource = MediaSource;
  windowObj.SourceBuffer = SourceBuffer;
  windowObj.TextEncoder = TextEncoder;
  windowObj.TextDecoder = TextDecoder;
  windowObj.ReadableStream = ReadableStream;
  windowObj.ReadableStreamDefaultReader = ReadableStreamDefaultReader;
  windowObj.Blob = Blob;
  windowObj.File = File;
  windowObj.FormData = FormData;
  windowObj.Headers = Headers;
  windowObj.Request = Request;
  windowObj.Response = Response;
  windowObj.AbortController = AbortController;
  windowObj.AbortSignal = AbortSignal;
  windowObj.PerformanceObserver = PerformanceObserver;

  // Minimal Trusted Types API: identity policies that preserve the string
  // value while satisfying libraries (e.g. Polymer sanitizers) that feature
  // detect `window.trustedTypes`.
  function TrustedHTML(value) {
    defineHidden(this, '_value', String(value), true);
  }
  TrustedHTML.prototype.toString = function () { return this._value; };
  TrustedHTML.prototype.valueOf = function () { return this._value; };
  function TrustedScript(value) {
    defineHidden(this, '_value', String(value), true);
  }
  TrustedScript.prototype.toString = function () { return this._value; };
  TrustedScript.prototype.valueOf = function () { return this._value; };
  function TrustedScriptURL(value) {
    defineHidden(this, '_value', String(value), true);
  }
  TrustedScriptURL.prototype.toString = function () { return this._value; };
  TrustedScriptURL.prototype.valueOf = function () { return this._value; };
  function makeTrustedTypePolicy(name, rules) {
    function invoke(kind, input) {
      const fn = rules && typeof rules[kind] === 'function' ? rules[kind] : null;
      if (fn) {
        const result = fn.call(rules, String(input));
        if (result !== null && result !== undefined) return String(result);
      }
      return String(input);
    }
    return {
      name: String(name),
      createHTML(value) { return new TrustedHTML(invoke('createHTML', value)); },
      createScript(value) { return new TrustedScript(invoke('createScript', value)); },
      createScriptURL(value) { return new TrustedScriptURL(invoke('createScriptURL', value)); },
    };
  }
  const trustedTypePolicies = new Map();
  const trustedTypesObj = {
    createPolicy(name, rules) {
      if (arguments.length < 1) {
        throw new TypeError("Failed to execute 'createPolicy' on 'TrustedTypePolicyFactory': 1 argument required.");
      }
      const key = String(name);
      const policy = makeTrustedTypePolicy(key, rules && typeof rules === 'object' ? rules : {});
      trustedTypePolicies.set(key, policy);
      return policy;
    },
    getPolicy(name) {
      const policy = trustedTypePolicies.get(String(name));
      return policy || null;
    },
    isHTML(value) { return value instanceof TrustedHTML; },
    isScript(value) { return value instanceof TrustedScript; },
    isScriptURL(value) { return value instanceof TrustedScriptURL; },
  };
  Object.defineProperty(trustedTypesObj, 'defaultPolicy', {
    enumerable: true,
    configurable: true,
    get: function () { return trustedTypePolicies.get('default') || null; },
  });
  windowObj.trustedTypes = trustedTypesObj;
  windowObj.TrustedHTML = TrustedHTML;
  windowObj.TrustedScript = TrustedScript;
  windowObj.TrustedScriptURL = TrustedScriptURL;
  windowObj.TrustedTypePolicy = function TrustedTypePolicy() { throw new TypeError('Illegal constructor'); };

  windowObj.__browser_mse_event = function (sourceId, sbId, eventType) {
    const sid = Number(sourceId);
    const type = String(eventType);
    let target = null;
    if (typeof sbId === 'number' && sbId >= 0) {
      target = mseSourceBuffers.get(sbId) || null;
    } else {
      target = mseSources.get(sid) || null;
    }
    if (!target) return;
    if (type === 'sourceclose' && target._sourceBuffers) {
      target._sourceBuffers = [];
    }
    dispatchEventObject(target, new Event(type), true);
    const webkitAliases = {
      sourceopen: 'webkitsourceopen',
      sourceended: 'webkitsourceended',
      sourceclose: 'webkitsourceclose',
    };
    if (webkitAliases[type]) {
      dispatchEventObject(target, new Event(webkitAliases[type]), true);
    }
  };
  windowObj.__browser_dispatch_message = function (dataJson, origin, sourceFrame) {
    let data = null;
    try {
      data = JSON.parse(String(dataJson));
    } catch (_e) {
      data = null;
    }
    const source = typeof sourceFrame === 'number' && sourceFrame >= 0
      ? makeWindowProxy(sourceFrame)
      : null;
    const event = new MessageEvent('message', {
      data: data,
      origin: String(origin || ''),
      source: source,
      ports: [],
    });
    event.isTrusted = true;
    dispatchEventObject(WINDOW_TARGET, event, true);
  };
  const windowHandlerNames = ['load', 'error', 'unhandledrejection', 'rejectionhandled', 'resize', 'scroll', 'message', 'pageshow', 'pagehide', 'beforeunload', 'unload', 'visibilitychange', 'focus', 'blur'];
  for (let i = 0; i < windowHandlerNames.length; i++) {
    if (!(windowHandlerNames[i] in windowObj)) windowObj['on' + windowHandlerNames[i]] = null;
  }
})(globalThis.__browser_native, globalThis.__browser_user_agent, globalThis.__browser_platform, globalThis.__browser_hardware_concurrency);
