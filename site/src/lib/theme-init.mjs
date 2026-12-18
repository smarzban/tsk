// Single-line anti-FOUC theme-init script shared verbatim by the landing page
// and Starlight docs so both surfaces share one CSP SHA-256 hash.
export const THEME_INIT_SCRIPT =
  "(()=>{var k='tsk-theme',s='starlight-theme',d=document.documentElement,t,l;try{l=localStorage;t=l.getItem(k)||l.getItem(s)}catch{}t=t==='light'?t:'dark';d.dataset.theme=d.style.colorScheme=t;try{l.setItem(k,t);l.setItem(s,t)}catch{}})()";
