function u(o){return o.replace(/\s+/g," ").trim().slice(0,80)}function a(o,s,t){const e=u(s),n=t.trim();(e||n)&&o.push({title:e,body:n})}function g(o){const s=o.replace(/\r\n?/g,`
`),t=[];for(const e of s.split(/^---\s*$/m)){const n=e.split(`
`),r=n.map((i,f)=>({line:i,index:f})).filter(({line:i})=>/^#{2,3}\s+/.test(i.trim()));if(!e.trim())continue;if(r.length>0){const i=n.slice(0,r[0].index).join(`
`).trim();i&&a(t,"",i),r.forEach((f,m)=>{const d=m+1<r.length?r[m+1].index:n.length;a(t,f.line.trim().replace(/^#{2,3}\s+/,""),n.slice(f.index+1,d).join(`
`))});continue}const l=n.findIndex(i=>i.trim()),c=l>=0?n[l].trim():"";c&&c.length<=80&&!c.startsWith("-")&&n.length-l>1?a(t,c,n.slice(l+1).join(`
`)):a(t,"",e)}return t}function h(o){return o.map((s,t)=>{const e=u(s.title)||`更新 ${t+1}`,n=s.body.trim();return n?`## ${e}

${n}`:`## ${e}`}).filter(Boolean).join(`

---

`)}export{g as p,h as s};
