import {MergeView} from '@codemirror/merge';import {EditorState} from '@codemirror/state';import {EditorView,lineNumbers} from '@codemirror/view';
export function renderCompare(parent:HTMLElement,disk:string,mine:string){
 const extensions=[EditorState.readOnly.of(true),EditorView.editable.of(false),lineNumbers(),EditorView.theme({'&':{height:'100%',background:'#1e1e1e',color:'#ddd'},'.cm-scroller':{overflow:'auto'},'.cm-gutters':{background:'#252526',color:'#aaa'}},{dark:true})];
 return new MergeView({parent,a:{doc:disk,extensions},b:{doc:mine,extensions},highlightChanges:true,gutter:true});
}
