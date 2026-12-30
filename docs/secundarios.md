# Encargo 12 · Modelos por vista

Análisis estático de Scarlett. Todas las direcciones con signo + son RVA hexadecimales. La opción de Pruebas «Sombras y reflejos más sencillos a velocidad» usa `title.haste_secondary`, desactivada de serie, o el bit 35 (34359738368) en una máscara de factores. Para aislarla, dejar apagados los bits 31 y 34, que sí cambian la principal. El bit 35 no los activa. Reutiliza el disparador, mínimo y retención de haste y tiene su propia vuelta de 0,4 s.

## Identificación

Se exige la pareja exacta de tipo en vista+8 y tabla virtual en vista+0. +0x35A4C18 y +0x35A4C5D leen esos campos. El tipo indexa la tabla de desplazamientos de +0x50E52E0. No es el índice de visibilidad de vista+0xC ni el número de la pasada de dibujo.

| Vista | Tipo | Tabla virtual |
| --- | --- | --- |
| Sombras solares en cascada | 0x16 (22) | +0x63DD9C0 |
| Reflejos de entorno y cubo | 0x12 (18) | +0x63DE4F0 |
| Espejos | 0x2B (43) | +0x63DDFB0 |

- **Sol.** +0x1D8850B llama al constructor. +0x5766976 carga 0x16 en R8D, +0x576697F pasa por +0x5766AF0 y +0x5766B20 hasta la escritura en +0x5766B9B. +0x5766984 y +0x5766992 instalan la tabla. Su entrada +0x58 apunta a +0x97DB10, que salta a +0x97DB60 en +0x97DB4D. Esta es la construcción de cascadas instrumentada por shadows.rs en +0x97E023, +0x97E579 y +0x97F542. Usa el banco +0x84DC9C0 + 0x2F50 + índice × 0x3360 en +0x97DBD3…+0x97DBF3. La entrada +0x68 apunta a +0x200DDE0. Su bucle en +0x200DE05 registra pasadas 0x17+i con +0x111C540, que salta a +0x111C550. Esta rutina lee el banco alterno en +0x111C60D…+0x111C639, toma el dato por cascada en +0x111C7DF y consulta el tipo 0x16 en +0x111C97F…+0x111C996. Solo se admite el tipo del constructor.
- **Reflejos.** +0x5C111A7 carga 0x12. +0x5C111B0 llama a +0x1AA4740, que pasa por +0x1AA4790 hasta la escritura en +0x1AA481B. +0x5C111B5…+0x5C111BF instalan la tabla. El constructor llama en +0x5C11295 a +0x5C11310, que registra `reflectiongbuffer` en +0x5C11481. Su entrada +0x68 (+0x798ED0) elige callback en +0x798EEA…+0x798F0E. +0x107CF8A y +0x107CF94 llaman a +0x32B1170. Esta función llama en +0x32B1508 a +0x32B2880, donde se elige entre `reflectiongbuffer` (+0x32B2BD0) y `cube` (+0x32B2C6F).
- **Espejos.** +0x1D1850F carga 0x2B y +0x1D18518 usa la misma cadena hasta +0x1AA481B. +0x1D18524…+0x1D1852E instalan la tabla. +0x1D18655 llama a +0x56FF7C0, que registra `deferredmirror`, sus variantes y `forwardmirror` en +0x56FF7C6…+0x56FF808. +0x329C045 usa 0x2B y +0x329C40C lee el identificador de `deferredmirror` guardado en +0x6ADE730.

**Corrección de la pista de la entrega 10.** +0x2607C17…+0x2607C1F forman el bit con vista+0xC. +0x2607C64 lee vista+8. +0x2607D03 y +0x2607D18 envían 0x56 y 0x12 a +0x2607D34, que acumula en +0x8FDC4E8. La etiqueta CASCADES de visible/emit.rs no identifica el tipo solar. Tampoco basta la agrupación main para identificar la cámara.

**Fuera.** La principal 0x23 (35) se construye en +0x5C0C5F9…+0x5C0C623 con tabla +0x63DDB40. También quedan fuera 0x56, 0x15 y cualquier otra pareja. No pude demostrar una vista de rayos en estas dos consultas. La construcción de geometría BVH en +0x4EE0430 y las otras llamadas a +0xB0760 no justifican atribuirles un tipo aquí.

## Qué se cambia y qué se conserva

+0x4EC70D1 y +0x5579B17 llaman a +0x6DFE0 con 1 o una escala del juego. El segundo sitio comprueba los cinco bytes E8 C4 44 AF FA antes de instalarse. Se captura una sola escala por selección. Solo en +0x6E11D y +0x6E14F se multiplica el sexto argumento de +0x35A4BF0 para la misma vista y modelo. +0x35A4C0F y +0x35A4CA7 lo pasan a +0xB0760. Se conservan las restricciones de nivel, los extremos de distancia, los lotes comunes, el fundido de visibilidad y el último umbral de desaparición.

Con un único nivel o un hueco en los punteros de modelo+0x50 se deja la consulta original. +0x6E313…+0x6E34F puede descartar niveles solares por el byte +0x2D1 del dibujable. Si tras todos los filtros ninguno de los bits de malla comprobados está activo en la máscara de cinco bits escrita en +0x6E2A0…+0x6E2AE, se repite la selección original con la escala del juego. Nunca se fuerza un bit de visibilidad. No hay cambios en resolución, población, emisión de rayos ni recursos compartidos.

Las pruebas Rust cubren rampa, corte, lista de clases, anidamiento, huecos y recuperación de máscara sin malla válida. Sin compilar ni ejecutar. Quedan por medir la cobertura real, la continuidad visual y el coste.
