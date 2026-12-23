// A letter on the company's paper: salary certificate or salary transfer letter. Texts come from data.json.
#let d = json("data.json")
// The colours of the web app: violet ink on white and lilac copies.
#let ink = rgb("#26123b")
#let violet = rgb("#5a2187")
#let muted = rgb("#6a5982")
#let line-col = rgb("#e2d8ee")
#let lilac = rgb("#f8f4fc")

#set document(title: d.title, author: d.company.name)
#set page(
  paper: "a4",
  margin: (x: 22mm, top: 18mm, bottom: 20mm),
  footer: context [
    #set text(7pt, fill: muted)
    #d.footer
  ],
)
#set text(font: d.fonts, size: 10pt, fill: ink, lang: d.lang, dir: if d.rtl { rtl } else { ltr })
#set par(leading: 0.7em, justify: true)

#grid(
  columns: (1fr, auto),
  [
    #text(16pt, weight: "bold", fill: violet)[#d.company.name]
    #v(-2mm)
    #text(8pt, fill: muted)[#d.company.address · #d.company.licence]
  ],
  align(end)[#text(8pt, fill: muted)[#d.reference_label] \ #text(9pt)[#d.reference] \ #text(9pt)[#d.date]],
)
#v(1mm)
#line(length: 100%, stroke: 1pt + violet)
#v(8mm)

#d.addressee
#v(4mm)
#align(center)[#text(13pt, weight: "bold")[#d.title]]
#v(4mm)

#for p in d.paragraphs [
  #p
  #v(2mm)
]

#v(2mm)
#block(fill: lilac, inset: 10pt, radius: 4pt, width: 100%)[
  #table(
    columns: (1fr, auto),
    stroke: (x, y) => (bottom: 0.4pt + line-col),
    inset: (x: 0pt, y: 5pt),
    ..d.amounts.map(a => ([#a.label], align(end)[#a.value])).flatten(),
    [#strong(d.total_label)], align(end)[#strong(d.total)],
  )
]
#v(4mm)

#for p in d.closing [
  #p
  #v(2mm)
]

#v(14mm)
#grid(
  columns: (1fr, 1fr),
  [
    #line(length: 55%, stroke: 0.6pt + muted)
    #d.signatory \
    #text(8pt, fill: muted)[#d.signatory_title]
  ],
  align(end)[
    #box(stroke: 1pt + violet, inset: 8pt, radius: 50%)[#text(7pt, fill: violet, weight: "bold")[#d.stamp]]
  ],
)
#v(1fr)
#text(7.5pt, fill: muted)[#d.notice]
