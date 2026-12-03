% Generic Academic Manuscript Document Class
\NeedsTeXFormat{LaTeX2e}
\ProvidesClass{styles/phdpaper}[2026/01/01 Generic Journal Manuscript Class]

\LoadClass[11pt,a4paper]{article}

\RequirePackage[margin=2.5cm]{geometry}
\RequirePackage{amsmath,amssymb}
\RequirePackage{graphicx}
\RequirePackage{booktabs}
\RequirePackage{microtype}
\RequirePackage[hidelinks]{hyperref}

\newcommand{\manuscripttitle}[1]{\title{#1}}
\newcommand{\corresponding}[1]{\thanks{Corresponding author: \texttt{#1}}}
